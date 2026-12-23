//! Main window: tabs, toolbar with the address bar, sidebar and status bar.

use crate::ui::{ButtonA11y as _, CenteredDialog as _, ResizableSpec};
use crate::i18n::{tr, trf};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::path::PathBuf;

use futures::StreamExt as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use std::rc::Rc;
use std::cell::Cell;
use gpui_kit::component::TitleBar;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _,
    h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::fs;
use crate::icons::{self, IconCache, IconKey};
use crate::ops;
use crate::pane::{self, DraggedFiles, FilePane, PaneEvent};
use crate::keymap;
use crate::preview::Preview;
use crate::settings::SettingsView;
use crate::session::{self, NamedWorkspace, Session, SessionLayout, SessionTab};
use crate::tree::FolderTree;

#[path = "workspace_split.rs"]
mod split;
use split::{PaneId, SplitLayout, TabPanes};

gpui_kit::actions!(
    folderfox,
    [
        NewTab,
        OpenInNewTab,
        CloseTab,
        ReopenTab,
        SearchTabs,
        PinTab,
        RenameTab,
        CloseDuplicateTabs,
        SplitHorizontal,
        SplitVertical,
        CloseSplitPane,
        NextTab,
        PrevTab,
        FocusAddress,
        GoToClipboardPath,
        FocusNextRegion,
        FocusPrevRegion,
        FocusFilter,
        ToggleDual,
        SwapPanes,
        SyncOtherPane,
        OpenInOtherPane,
        SwitchSide,
        SwitchSidePrev,
        AddressComplete,
        AddressCompletePrev,
        QuickJumpToggleMode,
        CopyOrRefresh,
        MoveToOther,
        TogglePreview,
        FocusSearch,
        OpenSettings,
        PinFolder,
        ToggleFilters,
        ToggleFocusMode,
        ToggleRail,
        OpenQuickCompare,
        CompareFiles,
        OpenSmartCollections,
        OpenCustomActions,
        OpenTimeMachine,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        QuickJumpOpen,
        OpenSemanticSearch,
        OpenTerminal,
        ToggleFolderSizes,
        ComparePanes,
        FindDuplicates,
        Undo,
        Redo,
        TypePath,
        OpenPalette,
        CreateTestData,
        OpenDesignGallery,
        MoveTabToNewWindow,
        NewWindow,
        OpenDiskUsage,
        OpenDownloads,
        OpenShelf,
        OpenWorkspaces,
        ToggleHopMode,
        OpenOrganizer,
        OpenPropChooser,
        OpenGitPanel,
        OpenRecycleBin,
        OpenCloudManager,
        OpenLocalSend,
        OpenSpeedTest,
    ]
);

const CONTEXT: &str = "Workspace";


/// A draggable divider between parts of the window.
#[derive(Clone, Copy, PartialEq)]
enum Splitter {
    Sidebar,
    Preview,
    /// Above the preview when it sits under the panes.
    PreviewBottom,
    Dual,
}

const SPLITTER_W: f32 = 5.;
const SIDEBAR_W: f32 = 210.;
/// Narrower than this the place names and the Places/Tree switch get cut.
const SIDEBAR_MIN_W: f32 = 170.;
const PREVIEW_W: f32 = 320.;
const PREVIEW_H: f32 = 280.;
/// Height of the vertical tab list in the sidebar (design px).
const VERTICAL_TABS_H: f32 = 220.;
const VERTICAL_TABS_MIN_H: f32 = 80.;
const VERTICAL_TABS_MAX_H: f32 = 520.;
/// Width a file list wants before the sidebar folds and the preview moves.
const PANE_MIN_W: f32 = 240.;
/// Height the lists keep above a preview under them: side header, column
/// header and three rows (design px).
const LISTS_MIN_H: f32 = 26. + 28. + 3. * 28.;
/// Path completions shown under the address bar at most.
const SUGGEST_MAX: usize = 12;

/// Start a drag from the painted dimensions, even if a saved value was constrained.
fn visible_split(saved: f32, width: f32) -> f32 {
    if width <= 0. {
        return saved;
    }
    let usable = (width - SPLITTER_W).max(0.);
    let min = PANE_MIN_W.min(usable / 2.);
    saved.clamp(min / width, (usable - min) / width)
}

fn visible_bottom_height(saved: f32, body: f32, per_pane: bool) -> f32 {
    let reserve = LISTS_MIN_H + if per_pane { 30. } else { 0. };
    if body > 0. { saved.min((body - reserve - SPLITTER_W).max(0.)) } else { saved }
}

struct Place {
    label: SharedString,
    path: PathBuf,
    icon: Lucide,
}

/// Maximum number of visible file rows offered as Hop mode targets.
const HOP_ROW_MAX: usize = 32;
/// Letters in hint-code order: the home row first, then the rest of the alphabet.
const HOP_ALPHABET: [char; 26] = [
    'a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l', 'q', 'w', 'e', 'r', 't', 'y', 'u', 'i', 'o', 'p', 'z', 'x', 'c', 'v', 'b',
    'n', 'm',
];

/// Short prefix-free jump hints for `count` targets: single home-row-first
/// letters while they fit, then home-row-first two-letter combinations
/// (`aa`, `as`, `ad`, ...). Mixing lengths is avoided so a short code can
/// never block a longer one.
pub fn generate_hop_codes(count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    if count <= HOP_ALPHABET.len() {
        return HOP_ALPHABET.iter().take(count).map(|c| c.to_string()).collect();
    }
    // Longer target lists use one uniform width so the set stays prefix-free.
    let mut width = 2usize;
    while width < 6 && 26usize.pow(width as u32) < count {
        width += 1;
    }
    let capacity = 26usize.pow(width as u32);
    let count = count.min(capacity);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut n = i;
        let mut chars = vec!['a'; width];
        for slot in (0..width).rev() {
            chars[slot] = HOP_ALPHABET[n % HOP_ALPHABET.len()];
            n /= HOP_ALPHABET.len();
        }
        out.push(chars.into_iter().collect());
    }
    out
}

/// Indices of `codes` that start with `prefix` (all of them for an empty prefix).
fn hop_matches(codes: &[String], prefix: &str) -> Vec<usize> {
    if prefix.is_empty() {
        return (0..codes.len()).collect();
    }
    codes
        .iter()
        .enumerate()
        .filter(|(_, code)| code.starts_with(prefix))
        .map(|(ix, _)| ix)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HopStep {
    /// Key is not a hint letter or matches no remaining hint.
    Ignore,
    /// More letters are needed; the prefix grew.
    Narrow(String),
    /// A complete, unique hint matched target `usize`.
    Execute(usize),
}

/// Feeds one letter into the typed hint prefix. Hints are prefix-free, so an
/// exact match is always unique and can jump at once.
fn hop_step(codes: &[String], prefix: &str, letter: char) -> HopStep {
    if !letter.is_ascii_alphabetic() {
        return HopStep::Ignore;
    }
    let mut next = prefix.to_ascii_lowercase();
    next.push(letter.to_ascii_lowercase());
    let matches = hop_matches(codes, &next);
    if matches.is_empty() {
        return HopStep::Ignore;
    }
    if matches.len() == 1 && codes[matches[0]] == next {
        return HopStep::Execute(matches[0]);
    }
    HopStep::Narrow(next)
}

/// What a Hop mode hint jumps to.
#[derive(Clone, Debug, PartialEq, Eq)]
enum HopTarget {
    /// A tab of the window-wide tab strip.
    Tab(usize),
    /// A tab of one side in per-pane tab mode.
    SideTab { side: usize, ix: usize },
    /// A visible breadcrumb segment in the address bar.
    Crumb(PathBuf),
    /// A pinned folder row in the visible sidebar.
    Pin(PathBuf),
    /// A visible top row of the active pane, by stable entry key.
    Row { key: String, label: String },
}

/// Active Hop mode: targets, their hint codes and the letters typed so far.
struct HopState {
    prefix: String,
    targets: Vec<HopTarget>,
    codes: Vec<String>,
}

/// The ASCII letter typed by a key event, if it was one.
fn hop_key_letter(ks: &Keystroke) -> Option<char> {
    if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
        return None;
    }
    let single = |text: &str| -> Option<char> {
        let mut chars = text.chars();
        let c = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        let c = c.to_ascii_lowercase();
        c.is_ascii_alphabetic().then_some(c)
    };
    ks.key_char.as_deref().and_then(single).or_else(|| single(&ks.key))
}

/// Compact high-contrast hint badge (`A`, `S`, `DF`, ...).
fn hop_badge(code: &str, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .px(crate::ui::s(4.))
        .h(crate::ui::s(16.))
        .min_w(crate::ui::s(16.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .bg(theme.primary)
        .text_color(theme.primary_foreground)
        .font_family(theme.mono_font_family.clone())
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .flex_shrink_0()
        .child(SharedString::from(code.to_ascii_uppercase()))
}

/// A saved named workspace snapshot for the modal list.
struct WorkspacesModal {
    workspace: WeakEntity<Workspace>,
    input: Entity<InputState>,
    list: Vec<session::NamedWorkspace>,
    selected: Option<usize>,
    error: Option<String>,
    _sub: Subscription,
}

/// One tab to open: a folder, or all panes of a split tab.
#[derive(Clone, Debug, Default)]
pub struct TabSpec {
    /// The folder; the first pane's when there is a `layout`.
    pub left: PathBuf,
    /// The panes of a copied, moved or closed tab.
    pub layout: Option<SessionLayout>,
    /// File to put the cursor on once the folder is listed.
    pub select: Option<String>,
    pub pinned: bool,
    pub custom_title: Option<String>,
}

impl TabSpec {
    fn folder(path: PathBuf) -> Self {
        Self { left: path, ..Self::default() }
    }

    /// The tab as it is now, for another window or to open it again.
    fn of_tab(tab: &TabPanes, cx: &App) -> Self {
        Self {
            left: tab.layout.first().read(cx).path.clone(),
            layout: Some(tab.saved_layout(cx)),
            custom_title: tab.custom_title.clone(),
            ..Self::default()
        }
    }
}

/// A tab being dragged (reorder, or out of the window into a new one).
#[derive(Clone)]
struct DraggedTab {
    ix: usize,
    title: SharedString,
}

/// The tab context menu and where it is anchored.
struct TabMenu {
    menu: Entity<PopupMenu>,
    pos: Point<Pixels>,
    _sub: Subscription,
}

/// The Back / Forward history popup and where it is anchored.
struct HistoryMenu {
    menu: Entity<PopupMenu>,
    pos: Point<Pixels>,
    _sub: Subscription,
}

/// The sidebar drive context menu and where it is anchored.
struct DriveMenu {
    menu: Entity<PopupMenu>,
    pos: Point<Pixels>,
    _sub: Subscription,
}

/// Main windows of this process, the most recently active last.
#[derive(Default)]
struct Mains(Vec<(AnyWindowHandle, WeakEntity<Workspace>)>);

impl Global for Mains {}

impl Mains {
    fn register(handle: AnyWindowHandle, ws: WeakEntity<Workspace>, cx: &mut App) {
        cx.default_global::<Mains>().0.push((handle, ws));
    }

    fn touch(id: EntityId, cx: &mut App) {
        let list = &mut cx.default_global::<Mains>().0;
        if let Some(i) = list.iter().position(|(_, w)| w.entity_id() == id) {
            let item = list.remove(i);
            list.push(item);
        }
    }

    /// The window used last that is still open.
    fn latest(cx: &mut App) -> Option<(AnyWindowHandle, WeakEntity<Workspace>)> {
        let list = &mut cx.default_global::<Mains>().0;
        list.retain(|(_, w)| w.upgrade().is_some());
        list.last().cloned()
    }
}

const RECENT_CLOSED_MAX: usize = 20;
/// The window showing the conflict question (one at a time for all windows).
static ASKING_CONFLICT: std::sync::Mutex<Option<WindowId>> = std::sync::Mutex::new(None);

/// Last submitted values of a text field, navigated with Up/Down: newest last,
/// unique, capped, with the in-progress text kept as a draft.
#[derive(Clone, Debug, Default)]
pub(crate) struct InputHistory {
    entries: Vec<String>,
    index: Option<usize>,
    draft: String,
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

pub struct Workspace {
    /// The window that restores and saves the session (the first one).
    /// Windows opened later, and the file-chooser, neither restore nor save it.
    owner: bool,
    /// Tab being dragged, set while the drag moves.
    tab_drag: Option<usize>,
    tab_menu: Option<TabMenu>,
    history_menu: Option<HistoryMenu>,
    drive_menu: Option<DriveMenu>,
    tabs: Vec<TabPanes>,
    /// Horizontal scroll offset of the main tab strip.
    tabs_scroll: ScrollHandle,
    /// Horizontal scroll offset of the address-bar breadcrumbs.
    crumbs_scroll: ScrollHandle,
    /// Path the breadcrumb scroll was last reset for.
    crumbs_path: Option<PathBuf>,
    /// Reveal the current tab on a switch or resize, without fighting the wheel.
    tab_position: Cell<Option<(usize, usize, TabStripLayout)>>,
    closed_tabs: Vec<TabSpec>,
    active: usize,
    /// Cached background counts for tab / breadcrumb hover cards.
    hover_summaries: HashMap<PathBuf, FolderSummaryState>,
    address: Entity<InputState>,
    address_editing: bool,
    addr_submit_gen: u64,
    address_history: InputHistory,
    /// Whole-disk search through Everything.
    search: Entity<InputState>,
    search_history: InputHistory,
    places: Vec<Place>,
    drives: Vec<fs::DriveInfo>,
    /// Plugged-in removable devices that are not mounted (Linux).
    idle_drives: Vec<fs::DriveInfo>,
    /// Windows Cloud Files sync roots (OneDrive, Google Drive, Nextcloud Desktop, Dropbox...).
    sync_roots: Vec<(String, PathBuf)>,
    /// WSL distribution names (Windows).
    wsl: Vec<String>,
    preview: Option<Entity<Preview>>,
    /// Ultrawide window, and the two settings about it, as last applied.
    wide: (bool, bool, bool),
    /// The preview was opened by `sync_wide`.
    wide_preview_open: bool,
    /// The user closed the preview on an ultrawide window.
    wide_preview_off: bool,
    /// The window material this window was last set to (`glass::sync`).
    glass_seen: Option<(bool, WindowBackgroundAppearance)>,
    /// The filter and grouping bar under the toolbar.
    show_filters: bool,
    /// Focus Mode (`FEN-021.1`): temporarily hides chrome (sidebar, command bar, status bar, preview)
    /// without mutating saved user UI preferences; active transfer/error cards remain visible.
    focus_mode: bool,
    /// Collapsed Rail mode (`FEN-021.1`): narrows the sidebar to a 44px icon rail.
    rail_collapsed: bool,
    /// Hover sidebar: the full panel slid out over the files, and which of
    /// the strip / the slid-out panel the pointer is over.
    sidebar_peek: bool,
    peek_over: [bool; 2],
    _peek_task: Option<Task<()>>,
    /// Whole-UI scale (Ctrl+= / Ctrl+-).
    ui_scale: f32,
    /// The disk search field brought up by Ctrl+E while it is hidden.
    search_open: bool,
    /// View size of the active pane, bottom right.
    /// Pinned folders in the sidebar.
    pins: Vec<PathBuf>,
    /// Folders visited, newest first (Ctrl+P).
    recent: Vec<PathBuf>,
    /// Network shares (\\server\share) visited by path, newest first.
    recent_net: Vec<PathBuf>,
    sidebar_w: f32,
    preview_w: f32,
    /// Left pane share a new pair of panes starts with. The share shown is the
    /// one in the split tree of the tab; dragging the divider sets both.
    split: f32,
    /// Divider being dragged: which, mouse position at start, value at start.
    dragging: Option<(Splitter, f32, f32)>,
    /// The folder the search field's hint names ("Search in …").
    search_scope: (PathBuf, crate::everything::Engine),
    /// Where the two panes (with their splitter) were last painted: the dual
    /// splitter follows the pointer within it, whatever sits left or right.
    center_box: Rc<Cell<Bounds<Pixels>>>,
    /// The row under the toolbars (lists, sidebar, preview) as last painted:
    /// a preview under the lists takes only what leaves them a few rows.
    body_box: Rc<Cell<Bounds<Pixels>>>,
    /// The preview sits under the panes instead of on the right.
    preview_bottom: bool,
    preview_h: f32,
    /// Height of the vertical tabs section in the sidebar, and the drag that
    /// resizes it: pointer y and height at the start (design px).
    vertical_tabs_h: f32,
    vertical_tabs_drag: Option<(f32, f32)>,
    last_bounds: Option<[f32; 4]>,
    last_maximized: bool,
    /// Folders completing what is typed in the address bar, and the
    /// highlighted one.
    suggest: Vec<PathBuf>,
    suggest_ix: Option<usize>,
    _suggest_task: Option<Task<()>>,
    /// Focus handle for keyboard region cycling (`Ctrl+F6` / `Ctrl+Shift+F6`).
    sidebar_focus: FocusHandle,
    /// Focus handle held while Hop mode (`Alt+J`) is active so `FilePane`
    /// keybindings (`Escape`, `Backspace`) do not hijack Hop keys.
    hop_focus: FocusHandle,
    /// The sidebar shows the folder tree instead of quick access.
    sidebar_tree: bool,
    tree: FolderTree,
    /// Dual mode with tabs of its own on each side: the tabs of each side
    /// and the open one. `tabs` then holds one tab with the open pair.
    per_pane: bool,
    side_tabs: [Vec<Entity<FilePane>>; 2],
    side_active: [usize; 2],
    /// Full-window settings view when open (replaces the file area below the title bar).
    settings_view: Option<Entity<SettingsView>>,
    /// Spring-loaded tab / breadcrumb / sidebar / tree hover target (~600 ms during drag).
    spring_tab: Option<usize>,
    /// Visual insertion marker during horizontal tab drag: `(target_ix, after)`.
    tab_drop_indicator: Option<(usize, bool)>,
    spring_crumb: Option<PathBuf>,
    spring_side: Option<PathBuf>,
    spring_tree: Option<PathBuf>,
    _spring_task: Option<Task<()>>,
    /// Active Hop mode (Alt+J): hint codes over tabs, crumbs, pins and rows.
    hop: Option<HopState>,
    /// Subscriptions of every pane, dropped with the pane.
    pane_subs: HashMap<EntityId, Vec<Subscription>>,
    _save_task: Option<Task<()>>,
    _jobs_task: Option<Task<()>>,
    /// Dev builds: redraws the performance badge once a second.
    _perf_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

/// Measuring aid: FOLDERFOX_NO_VIEW_CACHE=1 draws child views uncached.
fn no_view_cache() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("FOLDERFOX_NO_VIEW_CACHE").is_some())
}

/// A child view whose last layout and paint are reused while it is not notified.
fn cached_view<V: Render>(view: Entity<V>) -> AnyElement {
    if no_view_cache() {
        return view.into_any_element();
    }
    view.cached(StyleRefinement::default().size_full()).into_any_element()
}

fn search_hint(cx: &App) -> String {
    let key = keymap::shortcut("FocusSearch", cx);
    let engine = match crate::settings::General::get(cx).search_engine() {
        crate::everything::Engine::Index | crate::everything::Engine::FolderFox => tr("Поиск по индексу"),
        crate::everything::Engine::Fzf => tr("Поиск fzf"),
        crate::everything::Engine::Builtin => tr("Поиск по диску"),
        crate::everything::Engine::Auto => {
            if cfg!(windows) {
                tr("Поиск Everything")
            } else {
                tr("Поиск по диску (locate)")
            }
        }
    };
    if key.is_empty() {
        engine.to_string()
    } else {
        format!("{engine}  {key}")
    }
}

fn breadcrumbs(path: &Path) -> Vec<(String, PathBuf)> {
    if fs::is_home(path) {
        return vec![(tr("Главная").to_string(), path.to_path_buf())];
    }
    if crate::cloud_vfs::is_cloud(path) {
        return crate::cloud_vfs::crumbs(path);
    }
    if crate::disk_usage::is_page(path) {
        let mut parts = vec![(tr("Анализ диска").to_string(), PathBuf::from(crate::disk_usage::URI))];
        if let Some(dir) = crate::disk_usage::target(path) {
            parts.extend(breadcrumbs(&dir).into_iter().map(|(name, p)| (name, crate::disk_usage::page_of_root(&p))));
        }
        return parts;
    }
    if crate::gvfs::is_uri(path) || fs::is_shell_path(path) {
        return vec![(fs::display_name(path), path.to_path_buf())];
    }
    let mut parts: Vec<(String, PathBuf)> = Vec::new();
    let mut cur = PathBuf::new();
    for comp in path.components() {
        use std::path::Component;
        match comp {
            Component::Prefix(p) => {
                cur.push(comp.as_os_str());
                parts.push((p.as_os_str().to_string_lossy().into_owned(), cur.clone()));
            }
            Component::RootDir => {
                cur.push(comp.as_os_str());
                if let Some(last) = parts.last_mut() {
                    last.0.push(std::path::MAIN_SEPARATOR);
                    last.1 = cur.clone();
                } else {
                    parts.push(("/".to_string(), cur.clone()));
                }
            }
            Component::Normal(s) => {
                cur.push(s);
                parts.push((fs::shown_name(&cur), cur.clone()));
            }
            Component::CurDir | Component::ParentDir => {
                cur.push(comp.as_os_str());
            }
        }
    }
    if parts.is_empty() {
        parts.push((path.display().to_string(), path.to_path_buf()));
    }
    parts
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FolderSummary {
    folders: usize,
    files: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FolderSummaryState {
    Loading,
    Ready(FolderSummary),
    Unavailable,
}

/// Counts the direct children of a folder off the UI thread for the hover
/// cards on background tabs and parent breadcrumb segments.
fn measure_folder_summary(path: &Path) -> Option<FolderSummary> {
    if fs::is_home(path)
        || fs::is_shell_path(path)
        || crate::gvfs::is_uri(path)
        || crate::cloud_vfs::is_cloud(path)
    {
        return None;
    }
    let read = std::fs::read_dir(path).ok()?;
    let mut folders = 0usize;
    let mut files = 0usize;
    for entry in read.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            folders += 1;
        } else {
            files += 1;
        }
    }
    Some(FolderSummary { folders, files })
}

fn hover_card_view(
    path: PathBuf,
    title: String,
    summary: Option<FolderSummaryState>,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let path_text: SharedString = path.to_string_lossy().into_owned().into();
    let title_text: SharedString = title.into();
    gpui_kit::component::tooltip::Tooltip::element(move |_window, cx| {
        let muted = cx.theme().muted_foreground;
        let summary_line: Option<String> = match &summary {
            Some(FolderSummaryState::Loading) => Some(tr("считается…").to_string()),
            Some(FolderSummaryState::Ready(stats)) => {
                let total = stats.files + stats.folders;
                Some(trf(
                    "Объектов: {} (файлов {}, папок {})",
                    &[&total, &stats.files, &stats.folders],
                ))
            }
            Some(FolderSummaryState::Unavailable) | None => None,
        };
        v_flex()
            .gap_0p5()
            .min_w(crate::ui::s(150.))
            .max_w(crate::ui::s(360.))
            .child(div().font_weight(FontWeight::MEDIUM).truncate().child(title_text.clone()))
            .child(div().text_xs().text_color(muted).truncate().child(path_text.clone()))
            .when_some(summary_line, |d, line| {
                d.child(div().text_xs().text_color(muted).child(line))
            })
    })
    .build(window, cx)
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
        "smb://",
        "dav://",
        "davs://",
        "afp://",
        "nfs://",
    ];
    let lower = text.to_ascii_lowercase();
    SCHEMES
        .iter()
        .any(|scheme| lower.starts_with(scheme) && lower.len() > scheme.len())
}

/// True when an address-bar entry is a filename wildcard mask (`*.jpg`,
/// `*invoice*`, `report_?.pdf`) rather than a path, URI, alias, or command.
fn is_address_glob_query(raw: &str) -> bool {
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
fn parse_clipboard_path(raw: &str) -> Option<PathBuf> {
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
fn is_full_path_paste(text: &str) -> bool {
    parse_clipboard_path(text).is_some()
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(None, window, cx)
    }

    /// `initial`: tabs of a secondary window (None = the main window, which
    /// restores the session).
    fn build(initial: Option<Vec<TabSpec>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Only the first window of a normal run owns the session. A run with
        // a command line does not, unless it is the primary instance (then
        // the folders are extra tabs on top of the restored session).
        let owner = initial.is_none()
            && (!crate::instance::has_start_args() || crate::instance::is_primary());
        let address = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Путь")));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Поиск")));
        let subs = vec![
            // The scale set in the settings is saved with the session.
            cx.observe_global::<ScaleMode>(|this, cx| {
                this.ui_scale = scale_mode(cx).effective();
                this.schedule_save(cx);
            }),
            // Auto UI scale follows the display the window is on.
            cx.observe_window_display(window, |this, window, cx| {
                crate::ui::set_dpi(window.scale_factor());
                this.sync_auto_scale(window, cx);
            }),
            cx.observe_window_bounds(window, |this, window, cx| {
                crate::ui::set_dpi(window.scale_factor());
                this.sync_auto_scale(window, cx);
                this.sync_wide(window, cx);
                this.record_window_bounds(window, cx);
            }),
            // "As in the system": follow the OS switching light/dark at once,
            // with the palette and own colours of the new mode.
            cx.observe_window_appearance(window, |_, window, cx| {
                let a = cx.try_global::<crate::settings::Appearance>().cloned().unwrap_or_default();
                if a.mode.is_empty() || a.mode == "system" {
                    crate::settings::apply_appearance(a, Some(window), cx);
                }
            }),
            // Input hints and sidebar places follow the interface language & engine.
            cx.observe_global_in::<crate::settings::General>(window, |this, window, cx| {
                this.address.update(cx, |a, cx| a.set_placeholder(tr("Путь"), window, cx));
                this.search_scope = (PathBuf::new(), crate::everything::Engine::Auto);
                this.places = places();
                this.sync_wide(window, cx);
                cx.notify();
            }),
            cx.subscribe_in(&address, window, Self::on_address_event),
            cx.subscribe_in(&search, window, |this, input, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    let query = input.read(cx).value().to_string();
                    if !query.trim().is_empty() {
                        this.search_history.push(&query);
                    }
                    let pane = this.pane().clone();
                    pane.update(cx, |pane, cx| pane.search(query, window, cx));
                }
                // Emptied (the × button): back from the results to the folder.
                if let InputEvent::Change = ev {
                    this.search_history.reset();
                    if input.read(cx).value().is_empty() {
                        this.pane().clone().update(cx, |pane, cx| pane.leave_search(cx));
                    }
                }
                // A field brought up by Ctrl+E hides again once left empty.
                if let InputEvent::Blur = ev {
                    this.search_history.reset();
                    if this.search_open
                        && input.read(cx).value().is_empty()
                    {
                        this.search_open = false;
                        cx.notify();
                    }
                }
            }),
            // Sidebar icons arrive asynchronously.
            cx.observe(&IconCache::global(cx), |_, _, cx| cx.notify()),
            // The debounced save may not have run yet.
            cx.on_app_quit(|this, cx| {
                let state = this.owner.then(|| this.session(cx));
                async move {
                    if let Some(state) = state {
                        let _ = session::save(&state);
                    }
                }
            }),
            // The newest window is the target of folders from other launches.
            // Also clear any stale in-window drag when focus leaves the window
            // (e.g. double-clicking a file launches an external app before MouseUp).
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    crate::ui::set_dpi(window.scale_factor());
                    crate::ui::set_active_window(window.window_handle().window_id().as_u64());
                    Mains::touch(cx.entity_id(), cx);
                } else {
                    if this.tab_drag.take().is_some() {
                        cx.notify();
                    }
                    if cx.has_active_drag() {
                        cx.stop_active_drag(window);
                    }
                }
            }),
            // The owner closing while other windows live: save its state and
            // hand ownership to another surviving main window.
            cx.on_release(|this, cx| {
                if this.owner {
                    let state = this.session(cx);
                    let _ = session::save(&state);
                    cx.defer(|cx| {
                        if let Some((_, next)) = Mains::latest(cx) {
                            let _ = next.update(cx, |ws, cx| {
                                ws.owner = true;
                                ws.schedule_save(cx);
                            });
                        }
                    });
                }
            }),
        ];

        let mut this = Self {
            owner,
            tab_drag: None,
            tab_menu: None,
            history_menu: None,
            drive_menu: None,
            tabs: Vec::new(),
            tabs_scroll: ScrollHandle::new(),
            crumbs_scroll: ScrollHandle::new(),
            crumbs_path: None,
            tab_position: Cell::new(None),
            closed_tabs: Vec::new(),
            active: 0,
            hover_summaries: HashMap::new(),
            address,
            address_editing: false,
            addr_submit_gen: 0,
            address_history: InputHistory::default(),
            sidebar_focus: cx.focus_handle(),
            hop_focus: cx.focus_handle().tab_stop(false),
            search,
            search_history: InputHistory::default(),
            places: places(),
            drives: fs::drives()
                .into_iter()
                .map(|path| fs::DriveInfo { kind: fs::DriveKind::Fixed, path, label: String::new(), space: None, device: None, disk: None, mounted: true })
                .collect(),
            idle_drives: Vec::new(),
            sync_roots: Vec::new(),
            wsl: Vec::new(),
            preview: None,
            show_filters: false,
            focus_mode: false,
            rail_collapsed: false,
            sidebar_peek: false,
            peek_over: [false; 2],
            _peek_task: None,
            ui_scale: 1.0,
            search_open: false,
            pins: Vec::new(),
            recent: Vec::new(),
            recent_net: Vec::new(),
            sidebar_w: SIDEBAR_W,
            preview_w: PREVIEW_W,
            split: 0.5,
            dragging: None,
            search_scope: (PathBuf::new(), crate::everything::Engine::Auto),
            center_box: Rc::default(),
            body_box: Rc::default(),
            preview_bottom: false,
            wide: (false, false, false),
            wide_preview_open: false,
            wide_preview_off: false,
            glass_seen: None,
            preview_h: PREVIEW_H,
            vertical_tabs_h: VERTICAL_TABS_H,
            vertical_tabs_drag: None,
            last_bounds: None,
            last_maximized: false,
            suggest: Vec::new(),
            suggest_ix: None,
            _suggest_task: None,
            sidebar_tree: false,
            tree: FolderTree::default(),
            per_pane: false,
            side_tabs: [Vec::new(), Vec::new()],
            side_active: [0, 0],
            settings_view: None,
            spring_tab: None,
            tab_drop_indicator: None,
            spring_crumb: None,
            spring_side: None,
            spring_tree: None,
            _spring_task: None,
            hop: None,
            pane_subs: HashMap::new(),
            _save_task: None,
            _jobs_task: None,
            _perf_task: None,
            _subs: subs,
        };
        crate::ui::set_dpi(window.scale_factor());
        if window.is_window_active() {
            crate::ui::set_active_window(window.window_handle().window_id().as_u64());
        }
        this.restore(initial, window, cx);
        this.sync_wide(window, cx);
        Mains::register(window.window_handle(), cx.weak_entity(), cx);
        this.watch_drives(cx);
        this.watch_jobs(window, cx);
        #[cfg(windows)]
        cx.spawn(async move |this, cx| {
            let roots = cx
                .background_spawn(async move {
                    folderfox_win::syncroots::discover_all()
                        .into_iter()
                        .map(|r| (r.name, r.path))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.sync_roots = roots;
                cx.notify();
            });
        })
        .detach();
        #[cfg(windows)]
        cx.spawn(async move |this, cx| {
            let names = cx.background_spawn(async move { crate::wsl::distros() }).await;
            let _ = this.update(cx, |this, cx| {
                this.wsl = names;
                cx.notify();
            });
        })
        .detach();
        #[cfg(target_os = "linux")]
        cx.spawn(async move |this, cx| {
            let roots = cx
                .background_spawn(async move { crate::linux_ext::discover_cloud_roots() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.sync_roots = roots;
                cx.notify();
            });
        })
        .detach();
        this
    }

    /// Drives, devices and unmounted removable devices; blocks, so call it
    /// off the UI thread.
    fn load_drives() -> (Vec<fs::DriveInfo>, Vec<fs::DriveInfo>) {
        let (mut drives, idle): (Vec<_>, Vec<_>) = fs::all_drives().into_iter().partition(|d| d.mounted);
        // Phones and cameras (MTP) from "This PC".
        drives.extend(fs::devices().into_iter().map(|(path, label)| fs::DriveInfo {
            kind: fs::DriveKind::Device,
            path,
            label,
            space: None,
            device: None,
            disk: None,
            mounted: true,
        }));
        (drives, idle)
    }

    /// Stores the loaded drives; true when something changed.
    fn apply_drives(&mut self, drives: Vec<fs::DriveInfo>, idle: Vec<fs::DriveInfo>) -> bool {
        let changed = self.drives != drives || self.idle_drives != idle;
        if changed {
            self.drives = drives;
            self.idle_drives = idle;
        }
        changed
    }

    /// True when a visible pane shows the start page.
    fn home_visible(&self, cx: &App) -> bool {
        let mut panes: Vec<&Entity<FilePane>> = Vec::new();
        if let Some(tab) = self.tabs.get(self.active) {
            panes.extend(tab.layout.all_panes());
        }
        if self.per_pane {
            for side in 0..2 {
                panes.extend(self.side_tabs[side].get(self.side_active[side]));
            }
        }
        panes.iter().any(|p| fs::is_home(&p.read(cx).path))
    }

    /// Refreshes drive labels and free space in the background; drives also
    /// appear and disappear (USB sticks), so the start page polls faster.
    fn watch_drives(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let (drives, idle) = cx.background_spawn(async move { Self::load_drives() }).await;
                let updated = this.update(cx, |this, cx| {
                    if this.apply_drives(drives, idle) {
                        cx.notify();
                    }
                    cfg!(not(windows)) && this.home_visible(cx)
                });
                let Ok(fast) = updated else { break };
                let wait = if fast { 2 } else { 10 };
                cx.background_executor().timer(std::time::Duration::from_secs(wait)).await;
            }
        })
        .detach();
    }

    /// One-off drive refresh after a mount or eject.
    fn reload_drives(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (drives, idle) = cx.background_spawn(async move { Self::load_drives() }).await;
            let _ = this.update(cx, |this, cx| {
                if this.apply_drives(drives, idle) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Mounts an unplugged-but-unmounted device and opens it in `pane`.
    fn mount_idle(&mut self, dev: String, pane: Entity<FilePane>, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { fs::mount_device(&dev) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(path) => pane.update(cx, |p, cx| p.navigate(path, window, cx)),
                    Err(e) => window.push_notification(trf("Не удалось подключить: {}", &[&crate::i18n::say(&e)]), cx),
                }
                this.reload_drives(cx);
            });
        })
        .detach();
    }

    /// Unmounts a removable drive and powers it off; panes inside it go to
    /// the start page first.
    fn eject_removable(&mut self, drive: fs::DriveInfo, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dev) = drive.device.clone() else { return };
        // Panes inside the drive keep it busy, so they must leave first; a
        // failed eject then says so (they stay on the start page).
        let mut moved = false;
        for pane in self.all_panes() {
            if pane.read(cx).path.starts_with(&drive.path) {
                moved = true;
                pane.update(cx, |p, cx| p.navigate(PathBuf::from(fs::HOME), window, cx));
            }
        }
        let disk = drive.disk;
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { fs::eject_device(&dev, disk.as_deref()) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(true) => window.push_notification(tr("Можно извлечь"), cx),
                    Ok(false) => window.push_notification(tr("Отключено, но питание не снято"), cx),
                    Err(e) => {
                        let mut msg = trf("Не удалось извлечь: {}", &[&crate::i18n::say(&e)]);
                        if moved {
                            msg.push_str(&format!(" ({})", tr("панели переведены на главную")));
                        }
                        window.push_notification(msg, cx)
                    }
                }
                this.reload_drives(cx);
            });
        })
        .detach();
    }

    /// Reopens the tabs of the last run, or one tab at the start folder when a
    /// folder is given on the command line or nothing was saved.
    fn restore(&mut self, initial: Option<Vec<TabSpec>>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(specs) = initial {
            // A secondary window: tabs as asked, shared bits (pins, sizes)
            // from the saved session, but the UI scale stays as it is now.
            let mode = scale_mode(cx);
            if let Some(saved) = session::load() {
                self.restore_rest(&saved, window, cx);
            }
            set_scale_mode(mode, cx);
            self.ui_scale = mode.effective();
            self.sync_auto_scale(window, cx);
            if specs.is_empty() {
                self.add_tab(PathBuf::from(fs::HOME), window, cx);
            }
            for spec in specs {
                self.open_spec(spec, window, cx);
            }
            return;
        }
        // Folders from the command line (primary instance) open on top.
        let (args, args_local) = if self.owner {
            split_targets(crate::instance::arg_paths())
        } else {
            (Vec::new(), Vec::new())
        };
        let saved = session::load().filter(|_| self.owner).filter(|s| !s.tabs.is_empty());
        let Some(saved) = saved else {
            let has_ready = !args.is_empty();
            if !has_ready {
                // Keep at least one tab open before the first frame; if local
                // CLI paths resolve below, the first one replaces this tab.
                self.add_tab(start_path(), window, cx);
            }
            for spec in args {
                self.open_spec(spec, window, cx);
            }
            self.open_local_targets(args_local, !has_ready, window, cx);
            return;
        };
        self.restore_saved(saved, window, cx);
        for spec in args {
            self.open_spec(spec, window, cx);
        }
        self.open_local_targets(args_local, false, window, cx);
    }

    /// Resolves local command-line paths off the UI thread, then opens them.
    fn open_local_targets(
        &mut self,
        paths: Vec<PathBuf>,
        replace_initial: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let specs = cx
                .background_spawn(async move { paths.iter().filter_map(|p| resolve_local_target(p)).collect::<Vec<_>>() })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let mut iter = specs.into_iter();
                if replace_initial && this.tabs.len() == 1
                    && let Some(first) = iter.next()
                {
                    this.navigate(first.left, window, cx);
                    if let Some(name) = first.select {
                        this.pane().update(cx, |p, _| p.select_name(name));
                    }
                }
                for spec in iter {
                    this.open_spec(spec, window, cx);
                }
            });
        })
        .detach();
    }

    fn restore_saved(&mut self, saved: Session, window: &mut Window, cx: &mut Context<Self>) {
        self.preview_bottom = saved.preview_bottom;
        self.wide_preview_off = saved.wide_preview_off;
        self.preview_h = saved.preview_h.unwrap_or(PREVIEW_H).clamp(120., 1200.);
        self.sidebar_tree = saved.sidebar_tree;
        self.rail_collapsed = saved.rail_collapsed;
        if saved.per_pane && saved.side_tabs.iter().all(|s| !s.is_empty()) {
            for side in 0..2 {
                for p in &saved.side_tabs[side] {
                    let pane = self.new_pane(restore_session_path(p.clone()), window, cx);
                    self.side_tabs[side].push(pane);
                }
                self.side_active[side] = saved.side_active[side].min(self.side_tabs[side].len() - 1);
            }
            self.per_pane = true;
            self.restore_rest(&saved, window, cx);
            self.show_sides(saved.tabs.get(saved.active).is_some_and(|t| t.right_active));
            self.activate(0, window, cx);
            return;
        }
        let ratio = saved.split.unwrap_or(0.5);
        for tab in saved.tabs.clone() {
            let (zoom, sort_col, sort_desc) = (tab.zoom_level(), tab.sort_col, tab.sort_desc);
            let view = match tab.view.as_deref() {
                Some("list") => Some(crate::pane::ViewMode::List),
                Some("columns") => Some(crate::pane::ViewMode::Columns),
                Some(v) if v.starts_with("timeline") => Some(crate::pane::ViewMode::Timeline),
                _ => None,
            };
            let layout = self.open_layout(&tab.layout_or_pair(ratio), restore_session_path, window, cx);
            let apply_view = |pane: &Entity<FilePane>, cx: &mut Context<Self>| {
                if zoom.is_some() || sort_col.is_some() || view.is_some() {
                    pane.update(cx, |p, cx| {
                        p.restore_session_view(
                            zoom,
                            view,
                            tab.view.as_deref(),
                            sort_col.map(|col| (col, sort_desc.unwrap_or(false))),
                            cx,
                        );
                    });
                }
            };
            for pane in layout.all_panes() {
                apply_view(pane, cx);
            }
            self.tabs.push(TabPanes {
                layout,
                pinned: tab.pinned,
                custom_title: tab.custom_title.filter(|s| !s.trim().is_empty()),
            });
            self.activate(self.tabs.len() - 1, window, cx);
        }
        self.restore_rest(&saved, window, cx);
        self.activate(saved.active, window, cx);
    }

    /// Everything of a saved session except the tabs.
    fn restore_rest(&mut self, saved: &Session, window: &mut Window, cx: &mut Context<Self>) {
        if saved.preview {
            self.preview = Some(cx.new(Preview::new));
        }
        self.pins = saved.pins.clone();
        self.recent = saved.recent.clone();
        let mode = ScaleMode {
            manual: session::manual_scale(saved.ui_scale, saved.ui_scale_auto),
            auto: crate::ui::auto_scale_of(window, cx),
        };
        set_scale_mode(mode, cx);
        crate::ui::set_dpi(window.scale_factor());
        self.ui_scale = mode.effective();
        self.recent_net = saved.recent_net.clone();
        self.sidebar_w = saved.sidebar_w.unwrap_or(SIDEBAR_W).clamp(SIDEBAR_MIN_W, 600.);
        self.preview_w = saved.preview_w.unwrap_or(PREVIEW_W).clamp(180., 1200.);
        self.split = saved.split.unwrap_or(0.5).clamp(0.15, 0.85);
    }

    // ---- Named workspaces ---------------------------------------------------

    /// Snapshots the current window's tabs, panes, split and preview visibility.
    fn capture_named_workspace(&self, name: &str, cx: &App) -> NamedWorkspace {
        let state = self.session(cx);
        NamedWorkspace {
            name: name.trim().to_string(),
            tabs: state.tabs,
            active: state.active,
            per_pane: state.per_pane,
            side_tabs: state.side_tabs,
            side_active: state.side_active,
            split: Some(self.split),
            preview: self.preview.is_some(),
            color: None,
        }
    }

    fn apply_saved_tab_view(pane: &Entity<FilePane>, tab: &SessionTab, cx: &mut Context<Self>) {
        let (zoom, sort_col, sort_desc) = (tab.zoom_level(), tab.sort_col, tab.sort_desc);
        let view = match tab.view.as_deref() {
            Some("list") => Some(crate::pane::ViewMode::List),
            Some("columns") => Some(crate::pane::ViewMode::Columns),
            Some(v) if v.starts_with("timeline") => Some(crate::pane::ViewMode::Timeline),
            _ => None,
        };
        if zoom.is_none() && sort_col.is_none() && view.is_none() {
            return;
        }
        let timeline = tab.view.clone().unwrap_or_default();
        pane.update(cx, |p, cx| {
            if let Some(z) = zoom {
                p.set_zoom(z, cx);
            }
            if view == Some(crate::pane::ViewMode::Timeline) {
                p.restore_timeline(&timeline, cx);
            } else if let Some(v) = view {
                p.set_view_mode(v, cx);
            }
            if let Some(col) = sort_col {
                p.set_sort_state(col, sort_desc.unwrap_or(false), cx);
            }
        });
    }

    /// Replaces the current tabs/panes with a named workspace snapshot.
    fn apply_named_workspace(&mut self, saved: &NamedWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        let existing = |p: PathBuf| {
            if p.is_dir()
                || fs::is_home(&p)
                || crate::trash::is_trash(&p)
                || crate::disk_usage::is_page(&p)
                || crate::downloads_ui::is_page(&p)
                || crate::cloud_vfs::is_cloud(&p)
                || crate::gvfs::is_uri(&p)
            {
                p
            } else {
                start_path()
            }
        };
        self.settings_view = None;
        self.tab_menu = None;
        self.history_menu = None;
        self.drive_menu = None;
        self.spring_tab = None;
        self.spring_crumb = None;
        self.spring_side = None;
        self.spring_tree = None;
        self.hop = None;
        self.wide_preview_open = false;
        // Preview visibility from the snapshot; reuse an open preview view.
        self.preview = if saved.preview {
            match self.preview.take() {
                Some(prev) => Some(prev),
                None => Some(cx.new(Preview::new)),
            }
        } else {
            if let Some(prev) = self.preview.take() {
                prev.update(cx, |p, _| p.dispose(window));
            }
            None
        };
        self.split = saved.split.unwrap_or(0.5).clamp(0.15, 0.85);
        self.tabs.clear();
        self.side_tabs = [Vec::new(), Vec::new()];
        self.side_active = [0, 0];
        self.per_pane = false;
        self.active = 0;

        if saved.per_pane && saved.side_tabs.iter().all(|side| !side.is_empty()) {
            for side in 0..2 {
                for path in &saved.side_tabs[side] {
                    let pane = self.new_pane(existing(path.clone()), window, cx);
                    self.side_tabs[side].push(pane);
                }
                self.side_active[side] = saved.side_active[side].min(self.side_tabs[side].len() - 1);
            }
            self.per_pane = true;
            if saved.tabs.len() == 1 {
                let tab = &saved.tabs[0];
                if let Some(pane) = self.side_tabs[0].get(self.side_active[0]) {
                    Self::apply_saved_tab_view(pane, tab, cx);
                }
                if let Some(pane) = self.side_tabs[1].get(self.side_active[1]) {
                    Self::apply_saved_tab_view(pane, tab, cx);
                }
            }
            self.show_sides(saved.tabs.get(saved.active).is_some_and(|t| t.right_active));
            self.forget_closed_panes();
            self.activate(0, window, cx);
            return;
        }

        for tab in &saved.tabs {
            let layout = self.open_layout(&tab.layout_or_pair(self.split), existing, window, cx);
            for pane in layout.all_panes() {
                Self::apply_saved_tab_view(pane, tab, cx);
            }
            self.tabs.push(TabPanes {
                layout,
                pinned: tab.pinned,
                custom_title: tab.custom_title.clone().filter(|s| !s.trim().is_empty()),
            });
        }
        if self.tabs.is_empty() {
            let pane = self.new_pane(start_path(), window, cx);
            self.tabs.push(TabPanes::new(SplitLayout::single(pane)));
        }
        self.forget_closed_panes();
        let active = saved.active.min(self.tabs.len().saturating_sub(1));
        self.activate(active, window, cx);
        self.update_preview(cx);
        cx.notify();
    }

    fn open_workspaces_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = cx.weak_entity();
        let view = cx.new(|cx| WorkspacesModal::new(workspace, window, cx));
        let input = view.read(cx).input.clone();
        let first = Cell::new(true);
        window.open_resizable_centered(cx, ResizableSpec::design(560., 520., 420., 340.), move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            dialog
                .title(tr("Рабочие пространства"))
                .on_ok(|_, _, _| false)
                .child(view.clone())
                .footer(
                    h_flex().w_full().justify_end().child(
                        Button::new("ws-close")
                            .small()
                            .label(tr("Закрыть"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
        });
    }

    fn on_open_workspaces(&mut self, _: &OpenWorkspaces, window: &mut Window, cx: &mut Context<Self>) {
        self.hop = None;
        self.open_workspaces_dialog(window, cx);
    }

    // ---- Hop mode (Alt+J) ---------------------------------------------------

    fn hop_sidebar_shows_pins(&self, window: &Window, cx: &App) -> bool {
        let ui = crate::settings::General::get(cx).ui;
        if !ui.show_sidebar || self.focus_mode || self.sidebar_tree || self.settings_view.is_some() {
            return false;
        }
        // Same layout rules as `render`: a narrow window folds the sidebar to
        // the rail, where the pinned rows are not visible.
        let width = f32::from(window.viewport_size().width) / crate::ui::scale();
        let lists = self.tabs.get(self.active).map_or(1, |t| t.layout.columns()) as f32;
        let need = lists * PANE_MIN_W + (lists - 1.) * SPLITTER_W;
        let preview_right = self.preview.is_some() && !self.preview_bottom;
        let preview_w = if preview_right { self.preview_w + SPLITTER_W } else { 0. };
        let narrow = width < 720. || (width - (self.sidebar_w + SPLITTER_W) - preview_w < need);
        let effective_rail = self.rail_collapsed || narrow;
        !effective_rail
    }

    /// Top rows of the active pane, approximating the list order (folders
    /// first, the pane's sort column, hidden files setting).
    fn hop_pane_rows(&self, pane: &Entity<FilePane>, cx: &App) -> Vec<(String, String)> {
        let p = pane.read(cx);
        if fs::is_home(&p.path)
            || crate::disk_usage::is_page(&p.path)
            || crate::downloads_ui::is_page(&p.path)
            || p.is_search()
        {
            return Vec::new();
        }
        let general = crate::settings::General::get(cx);
        let (col, desc) = p.sort_state();
        let mut entries: Vec<&fs::Entry> = p
            .entries()
            .iter()
            .filter(|e| {
                (general.show_hidden || !e.hidden) && (general.show_system || !e.system)
            })
            .collect();
        let size_of = |e: &fs::Entry| e.size;
        entries.sort_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                let by_col = match col {
                    crate::pane::COL_MODIFIED => a.modified.cmp(&b.modified),
                    crate::pane::COL_TYPE => a.dir().cmp(&b.dir()).then_with(|| a.ext.cmp(&b.ext)),
                    crate::pane::COL_SIZE => size_of(a).cmp(&size_of(b)),
                    crate::pane::COL_LINK_TARGET => a.target().cmp(&b.target()),
                    _ => std::cmp::Ordering::Equal,
                };
                let ord = by_col.then_with(|| fs::natural_cmp(&a.sort_name(), &b.sort_name()));
                if desc { ord.reverse() } else { ord }
            })
        });
        entries
            .into_iter()
            .take(HOP_ROW_MAX)
            .map(|e| (e.key(), e.shown(true).to_string()))
            .collect()
    }

    fn build_hop_state(&self, window: &Window, cx: &App) -> Option<HopState> {
        let mut targets: Vec<HopTarget> = Vec::new();
        let settings_open = self.settings_view.is_some();
        if self.per_pane {
            if !settings_open {
                for side in 0..2 {
                    for ix in 0..self.side_tabs[side].len() {
                        targets.push(HopTarget::SideTab { side, ix });
                    }
                }
            }
        } else {
            for ix in 0..self.tabs.len() {
                targets.push(HopTarget::Tab(ix));
            }
        }
        if !settings_open && !self.address_editing {
            let pane = self.pane().read(cx);
            if !pane.is_search() {
                let width = f32::from(window.viewport_size().width) / crate::ui::scale();
                let max_crumbs = if width < 780. {
                    3
                } else if width < 1050. {
                    4
                } else {
                    6
                };
                let crumbs = compact_crumbs(&breadcrumbs(&pane.path), max_crumbs);
                for (_, path) in crumbs {
                    targets.push(HopTarget::Crumb(path));
                }
            }
        }
        if self.hop_sidebar_shows_pins(window, cx) {
            for pin in &self.pins {
                targets.push(HopTarget::Pin(pin.clone()));
            }
        }
        if !settings_open {
            let rows = self.hop_pane_rows(self.pane(), cx);
            for (key, label) in rows {
                targets.push(HopTarget::Row { key, label });
            }
        }
        if targets.is_empty() {
            return None;
        }
        let codes = generate_hop_codes(targets.len());
        let count = codes.len().min(targets.len());
        targets.truncate(count);
        Some(HopState { prefix: String::new(), targets, codes })
    }

    fn hop_hint_for(&self, target: &HopTarget) -> Option<String> {
        let hop = self.hop.as_ref()?;
        let ix = hop.targets.iter().position(|t| t == target)?;
        let code = hop.codes.get(ix)?;
        if hop.prefix.is_empty() || code.starts_with(&hop.prefix) {
            Some(code.to_ascii_uppercase())
        } else {
            None
        }
    }

    fn hop_rows_overlay(&self, cx: &App) -> Option<AnyElement> {
        let hop = self.hop.as_ref()?;
        let mut items: Vec<(String, String)> = Vec::new();
        for (ix, target) in hop.targets.iter().enumerate() {
            if let HopTarget::Row { label, .. } = target {
                let code = hop.codes.get(ix)?;
                if hop.prefix.is_empty() || code.starts_with(&hop.prefix) {
                    items.push((code.to_ascii_uppercase(), label.clone()));
                }
            }
        }
        if items.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let grid = h_flex()
            .flex_wrap()
            .gap_1()
            .children(items.into_iter().map(|(code, label)| {
                h_flex()
                    .w(crate::ui::s(186.))
                    .gap_1()
                    .items_center()
                    .child(hop_badge(&code, cx))
                    .child(div().min_w_0().truncate().text_xs().text_color(theme.foreground).child(label))
            }));
        Some(
            div()
                .id("hop-rows-overlay")
                .absolute()
                .top(crate::ui::s(4.))
                .left(crate::ui::s(4.))
                .max_w(crate::ui::s(400.))
                .p_1p5()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow_lg()
                .child(grid)
                .into_any_element(),
        )
    }

    fn hop_status_banner(&self, cx: &App) -> Option<AnyElement> {
        let hop = self.hop.as_ref()?;
        let theme = cx.theme();
        let text: SharedString = if hop.prefix.is_empty() {
            tr("Режим перехода: введите буквы подсказки  ·  Esc — отмена").into()
        } else {
            trf(
                "Режим перехода: {}  ·  Backspace — стереть, Esc — отмена",
                &[&hop.prefix.to_ascii_uppercase()],
            )
            .into()
        };
        Some(
            div()
                .absolute()
                .top(crate::ui::s(86.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    h_flex()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .shadow_lg()
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(Icon::new(Lucide::Command).size_3p5().text_color(theme.primary))
                        .child(text),
                )
                .into_any_element(),
        )
    }

    fn on_toggle_hop_mode(&mut self, _: &ToggleHopMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.hop.is_some() {
            self.hop = None;
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        if self.address_editing {
            self.address_editing = false;
            self.clear_suggestions();
        }
        self.hop = self.build_hop_state(window, cx);
        if self.hop.is_some() {
            self.hop_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn on_fullscreen_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if ks.key.as_str() == "f11"
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.shift
            && !ks.modifiers.platform
        {
            cx.stop_propagation();
            window.toggle_fullscreen();
        }
    }

    fn on_hop_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.hop.is_none() {
            return;
        }
        let ks = &ev.keystroke;
        if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
            return;
        }
        let key = ks.key.as_str();
        if key == "escape" {
            cx.stop_propagation();
            self.hop = None;
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        if key == "backspace" {
            cx.stop_propagation();
            let cancel = match self.hop.as_mut() {
                Some(hop) => hop.prefix.pop().is_none(),
                None => true,
            };
            if cancel {
                self.hop = None;
                self.focus_active(window, cx);
            }
            cx.notify();
            return;
        }
        let Some(letter) = hop_key_letter(ks) else { return };
        cx.stop_propagation();
        let step = match self.hop.as_ref() {
            Some(hop) => hop_step(&hop.codes, &hop.prefix, letter),
            None => return,
        };
        match step {
            HopStep::Ignore => {}
            HopStep::Narrow(prefix) => {
                if let Some(hop) = self.hop.as_mut() {
                    hop.prefix = prefix;
                }
                cx.notify();
            }
            HopStep::Execute(ix) => {
                let target = self.hop.as_ref().and_then(|hop| hop.targets.get(ix).cloned());
                self.hop = None;
                if let Some(target) = target {
                    self.execute_hop_target(target, window, cx);
                }
                cx.notify();
            }
        }
    }

    fn execute_hop_target(&mut self, target: HopTarget, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            HopTarget::Tab(ix) => {
                if ix < self.tabs.len() {
                    self.settings_view = None;
                    self.activate(ix, window, cx);
                }
            }
            HopTarget::SideTab { side, ix } => {
                if side < 2 && ix < self.side_tabs[side].len() {
                    self.activate_side(side, ix, window, cx);
                }
            }
            HopTarget::Crumb(path) | HopTarget::Pin(path) => self.navigate(path, window, cx),
            HopTarget::Row { key, .. } => self.hop_jump_row(key, window, cx),
        }
    }

    /// Focuses the active pane and moves its selection to the row with `key`.
    /// The row order lives in `FilePane`, so step through its own
    /// SelectFirst/SelectNext actions until the cursor reports the target;
    /// works in table and grid views alike.
    fn hop_jump_row(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        pane.update(cx, |p, cx| p.focus(window, cx));
        window.dispatch_action(Box::new(crate::pane::SelectFirst), cx);
        cx.spawn_in(window, async move |this, cx| {
            let mut last: Option<String> = None;
            let mut same = 0usize;
            for _ in 0..160 {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(6))
                    .await;
                let current = match this.update(cx, |ws, cx| {
                    ws.pane()
                        .read(cx)
                        .cursor_item()
                        .map(|(_, e)| e.key())
                }) {
                    Ok(current) => current,
                    Err(_) => return,
                };
                if current.as_deref() == Some(key.as_str()) {
                    return;
                }
                if current.is_none() {
                    return;
                }
                if current == last {
                    same += 1;
                    if same >= 3 {
                        return;
                    }
                } else {
                    same = 0;
                    last = current;
                }
                let _ = this.update_in(cx, |_, window, cx| {
                    let grid = pane.read(cx).is_grid();
                    if grid {
                        window.dispatch_action(Box::new(crate::pane::SelectRight), cx);
                    } else {
                        window.dispatch_action(Box::new(crate::pane::SelectNext), cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Pins the folder under the cursor, or the current folder; again unpins.
    fn on_pin_folder(&mut self, _: &PinFolder, _: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().read(cx);
        let path = match pane.cursor_item() {
            Some((p, e)) if e.is_dir => p,
            _ => pane.path.clone(),
        };
        if self.pins.contains(&path) {
            self.unpin(&path, cx);
        } else {
            self.pin(path, cx);
        }
    }

    fn pin(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.pins.contains(&path) {
            self.pins.push(path);
            self.schedule_save(cx);
            cx.notify();
        }
    }

    fn unpin(&mut self, path: &PathBuf, cx: &mut Context<Self>) {
        self.pins.retain(|p| p != path);
        self.schedule_save(cx);
        cx.notify();
    }

    /// The status bar slider shows the active pane's view size.
    fn sync_zoom(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
    }

    /// Manual scale (Ctrl+= / Ctrl+-); `None` goes back to the automatic one.
    fn set_ui_scale(&mut self, scale: Option<f32>, cx: &mut Context<Self>) {
        let mut mode = scale_mode(cx);
        mode.manual = scale.map(|v| ((v * 20.).round() / 20.).clamp(crate::ui::SCALE_MIN, crate::ui::SCALE_MAX));
        set_scale_mode(mode, cx);
        self.ui_scale = mode.effective();
        self.schedule_save(cx);
        cx.refresh_windows();
    }

    /// Recomputes the automatic scale for the display this window is on.
    fn sync_auto_scale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The scale factor is taken by each window when it draws; this one
        // draws again on its new display.
        crate::ui::set_dpi(window.scale_factor());
        cx.notify();
        let mut mode = scale_mode(cx);
        let auto = crate::ui::auto_scale_of(window, cx);
        if (mode.auto - auto).abs() < 0.001 {
            return;
        }
        mode.auto = auto;
        set_scale_mode(mode, cx);
        self.ui_scale = mode.effective();
        cx.refresh_windows();
    }

    /// Keeps \\server\share of a UNC path in the "Сеть" section.
    fn remember_share(&mut self, path: &std::path::Path) {
        let text = path.to_string_lossy();
        let Some(rest) = text.strip_prefix("\\\\") else { return };
        let mut parts = rest.split('\\').filter(|p| !p.is_empty());
        let (Some(server), Some(share)) = (parts.next(), parts.next()) else { return };
        if server == "?" || server == "." {
            return;
        }
        let root = PathBuf::from(format!("\\\\{server}\\{share}"));
        self.recent_net.retain(|p| p != &root);
        self.recent_net.insert(0, root);
        self.recent_net.truncate(10);
    }

    pub(crate) fn on_open_semantic_search(&mut self, _: &OpenSemanticSearch, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.pane().read(cx).path.clone();
        crate::semantic_ui::open(root, cx.entity().downgrade(), window, cx);
    }

    fn on_quick_jump(&mut self, _: &QuickJumpOpen, window: &mut Window, cx: &mut Context<Self>) {
        let mut items: Vec<PathBuf> = Vec::new();
        let mut push = |p: &PathBuf| {
            if !items.contains(p) {
                items.push(p.clone());
            }
        };
        self.recent.iter().for_each(&mut push);
        self.pins.iter().for_each(&mut push);
        self.places.iter().for_each(|p| push(&p.path));
        self.drives.iter().for_each(|d| push(&d.path));
        let ws = cx.entity().downgrade();
        let root = self.pane().read(cx).path.clone();
        let view = cx.new(|cx| QuickJump::new(items, root, ws, window, cx));
        let input = view.read(cx).input.clone();
        let first = std::cell::Cell::new(true);
        window.open_centered(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            dialog.title(tr("Быстрый переход")).w(crate::ui::s(680.)).child(view.clone())
        });
    }

    fn on_palette(&mut self, _: &OpenPalette, window: &mut Window, cx: &mut Context<Self>) {
        crate::palette::open(cx.entity().downgrade(), window, cx);
    }

    fn on_open_terminal(&mut self, _: &OpenTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let dir = {
            let pane = self.pane().read(cx);
            let selected = pane.selected_paths();
            match selected.as_slice() {
                [one] if one.is_dir() => one.clone(),
                _ => match pane.cursor_item() {
                    Some((p, e)) if e.is_dir && selected.is_empty() => p,
                    _ => pane.path.clone(),
                },
            }
        };
        let Some(dir) = fs::local_folder(&dir) else {
            window.push_notification(tr("Терминал открывается только в папках на этом компьютере"), cx);
            return;
        };
        let custom = crate::settings::General::get(cx).terminal;
        if let Err(e) = ops::open_terminal(&dir, Some(&custom)) {
            window.push_notification(trf("Терминал: {}", &[&crate::i18n::say(&e)]), cx);
        }
    }

    fn record_window_bounds(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.owner {
            return;
        }
        let wb = window.window_bounds();
        let (maximized, rect) = match wb {
            WindowBounds::Maximized(b) => (true, b),
            WindowBounds::Windowed(b) | WindowBounds::Fullscreen(b) => (false, b),
        };
        let arr = [
            f32::from(rect.origin.x),
            f32::from(rect.origin.y),
            f32::from(rect.size.width),
            f32::from(rect.size.height),
        ];
        let valid = arr.iter().all(|v| v.is_finite()) && arr[2] >= 400. && arr[3] >= 300.;
        let next_bounds = valid.then_some(arr).or(self.last_bounds);
        if next_bounds != self.last_bounds || maximized != self.last_maximized {
            self.last_bounds = next_bounds;
            self.last_maximized = maximized;
            self.schedule_save(cx);
        }
    }

    /// Reloads only cloud panes whose specific account revision advanced.
    fn reload_cloud_panes(&self, seen_accounts: &mut HashMap<String, u64>, cx: &mut Context<Self>) {
        for p in self.all_panes() {
            let path = p.read(cx).path.clone();
            if let Some((account, _)) = crate::cloud_vfs::parse(&path) {
                let rev = crate::cloud_vfs::dirty_revision_for(&account);
                let prev = seen_accounts.get(&account).copied().unwrap_or(0);
                if rev != prev {
                    seen_accounts.insert(account, rev);
                    p.update(cx, |pane, cx| pane.reload(cx));
                }
            } else if crate::cloud_vfs::is_cloud(&path) {
                p.update(cx, |pane, cx| pane.reload(cx));
            }
        }
    }

    fn reload_affected_panes(&self, dirs: &[PathBuf], cx: &mut Context<Self>) {
        crate::tags::apply_pending(cx);
        for p in self.all_panes() {
            let cur = p.read(cx).path.clone();
            if dirs.is_empty() || dirs.iter().any(|d| crate::util::path_eq(&cur, d)) {
                p.update(cx, |pane, cx| pane.reload(cx));
            }
        }
    }

    /// Every live pane, also in hidden tabs, split trees and per-side tabs.
    fn all_panes(&self) -> Vec<Entity<FilePane>> {
        let mut panes: Vec<Entity<FilePane>> = Vec::new();
        let mut seen: HashSet<EntityId> = HashSet::new();
        let mut push = |p: Entity<FilePane>| {
            if seen.insert(p.entity_id()) {
                panes.push(p);
            }
        };
        for t in &self.tabs {
            for p in t.layout.all_panes() {
                push(p.clone());
            }
        }
        for side in &self.side_tabs {
            for p in side {
                push(p.clone());
            }
        }
        panes
    }

    /// Reads again every pane that shows something a finished operation changed.
    fn reload_touched_panes(&self, done: &[ops::Touched], cx: &mut Context<Self>) {
        self.tell_disk_views(done.iter().flat_map(|t| t.folders()).collect(), cx);
        for p in self.all_panes() {
            let cur = p.read(cx).path.clone();
            // Clouds have their own monotonic revision (`cloud_vfs::dirty_revision`).
            // The Recycle Bin has no watcher: any operation may have filled it.
            let bin = crate::trash::is_trash(&cur);
            if !crate::cloud_vfs::is_cloud(&cur) && (bin || done.iter().any(|t| t.affects(&cur))) {
                p.update(cx, |pane, cx| pane.reload(cx));
            }
        }
    }

    /// The open disk analyzers look at these folders again.
    fn tell_disk_views(&self, dirs: Vec<PathBuf>, cx: &mut Context<Self>) {
        for p in self.all_panes() {
            if let Some(view) = p.read(cx).disk_view().cloned() {
                view.update(cx, |v, cx| v.changed(dirs.clone(), cx));
            }
        }
    }

    fn on_undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        // Enqueue synchronously on the UI thread to preserve exact keypress FIFO order.
        let rx = crate::history::dispatch_undo();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    rx.recv().unwrap_or_else(|_| Err(tr("Очередь отмены недоступна").to_string()))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match res {
                Ok(done) => {
                    this.reload_affected_panes(&done.affected_dirs, cx);
                    this.tell_disk_views(done.affected_dirs.to_vec(), cx);
                    window.push_notification(done.message, cx);
                }
                Err(e) => window.push_notification(crate::i18n::say(&e), cx),
            });
        })
        .detach();
    }

    fn on_redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        let rx = crate::history::dispatch_redo();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    rx.recv().unwrap_or_else(|_| Err(tr("Очередь отмены недоступна").to_string()))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match res {
                Ok(done) => {
                    this.reload_affected_panes(&done.affected_dirs, cx);
                    this.tell_disk_views(done.affected_dirs.to_vec(), cx);
                    window.push_notification(done.message, cx);
                }
                Err(e) => window.push_notification(crate::i18n::say(&e), cx),
            });
        })
        .detach();
    }

    fn on_find_duplicates(&mut self, _: &FindDuplicates, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.pane().read(cx).path.clone();
        if fs::is_home(&dir)
            || fs::is_shell_path(&dir)
            || crate::gvfs::is_uri(&dir)
            || fs::archive::split(&dir).is_some()
            || !dir.is_dir()
        {
            window.push_notification(tr("Поиск дубликатов работает только в обычных папках"), cx);
            return;
        }
        let ws_rev = cx.entity().downgrade();
        let ws_chg = cx.entity().downgrade();
        type RevealFn = Rc<dyn Fn(PathBuf, &mut Window, &mut App)>;
        type ChangedFn = Rc<dyn Fn(&mut Window, &mut App)>;
        let reveal: RevealFn = Rc::new(move |file, window, cx| {
            let parent = fs::parent_of(&file);
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned());
            if let Some(parent) = parent {
                let _ = ws_rev.update(cx, |ws, cx| {
                    let pane = ws.pane().clone();
                    pane.update(cx, |p, cx| {
                        p.navigate(parent, window, cx);
                        if let Some(name) = name {
                            p.select_name(name);
                        }
                    });
                });
            }
        });
        let on_changed: ChangedFn = Rc::new(move |_, cx| {
            let _ = ws_chg.update(cx, |ws, cx| ws.reload_affected_panes(&[], cx));
        });
        crate::dupes::open(dir, reveal, on_changed, window, cx);
    }

    /// Marks entries that differ between the active and the other pane and
    /// selects in each what the other lacks or has older (F5 then copies them
    /// across).
    fn on_compare(&mut self, _: &ComparePanes, window: &mut Window, cx: &mut Context<Self>) {
        let tab = &self.tabs[self.active];
        let Some(right) = tab.right.clone() else {
            window.push_notification(tr("Сравнение работает в двух панелях (Ctrl+\\)"), cx);
            return;
        };
        let left = tab.left.clone();
        if crate::util::path_eq(&left.read(cx).path, &right.read(cx).path) {
            window.push_notification(tr("В обеих панелях открыта одна папка"), cx);
            return;
        }
        let snap = |p: &Entity<FilePane>, cx: &App| -> Vec<CompareEntry> {
            p.read(cx)
                .entries()
                .iter()
                .map(|e| CompareEntry {
                    entry_key: e.key(),
                    name: e.name.clone(),
                    is_dir: e.is_dir,
                    size: e.size,
                    modified: e.modified,
                })
                .collect()
        };
        let res = compare_pane_entries(&snap(&left, cx), &snap(&right, cx));
        let has_diffs = res.only_left + res.only_right + res.differing_pairs > 0;
        left.update(cx, |p, cx| p.set_marks(res.left_marks, cx));
        right.update(cx, |p, cx| p.set_marks(res.right_marks, cx));
        window.push_notification(
            if !has_diffs {
                tr("По размеру и дате отличий на этом уровне нет (вложенные папки и содержимое не проверялись)").to_string()
            } else {
                trf(
                    "Слева: {}, справа: {}, отличаются: {}. Выделено для копирования (F5)",
                    &[&res.only_left, &res.only_right, &res.differing_pairs],
                )
            },
            cx,
        );
    }

    fn on_toggle_preview(&mut self, _: &TogglePreview, window: &mut Window, cx: &mut Context<Self>) {
        self.flip_preview(window, cx);
        // Chosen by hand: `sync_wide` keeps to it.
        self.wide_preview_open = false;
        if self.wide.0 {
            self.wide_preview_off = self.preview.is_none();
        }
    }

    fn flip_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preview = match self.preview.take() {
            Some(prev) => {
                prev.update(cx, |p, _| p.dispose(window));
                None
            }
            None => Some(cx.new(Preview::new)),
        };
        self.update_preview(cx);
        self.schedule_save(cx);
        cx.notify();
    }

    /// Points the preview at the active pane's cursor entry.
    fn update_preview(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = self.preview.clone() else { return };
        let item = self.pane().read(cx).cursor_item();
        preview.update(cx, |preview, cx| preview.show(item, cx));
    }

    fn session(&self, cx: &App) -> Session {
        Session {
            active: self.active,
            tabs: self
                .tabs
                .iter()
                .map(|t| {
                    let p = t.active().read(cx);
                    let (sort_col, sort_desc) = p.sort_state();
                    SessionTab {
                        left: t.left.read(cx).path.clone(),
                        right: t.right.as_ref().map(|r| r.read(cx).path.clone()),
                        right_active: t.right.as_ref() == Some(t.active()),
                        layout: Some(t.saved_layout(cx)),
                        zoom: Some(crate::pane::zoom_to_old(p.zoom())),
                        zoom_f: Some(p.zoom()),
                        sort_col: Some(sort_col),
                        sort_desc: Some(sort_desc),
                        pinned: t.pinned,
                        custom_title: t.custom_title.clone(),
                        view: match p.view_mode() {
                            crate::pane::ViewMode::List => Some("list".into()),
                            crate::pane::ViewMode::Columns => Some("columns".into()),
                            crate::pane::ViewMode::Timeline => Some(p.timeline_state()),
                            _ => None,
                        },
                    }
                })
                .collect(),
            // One opened for the ultrawide window comes back by itself.
            preview: self.preview.is_some() && !self.wide_preview_open,
            wide_preview_off: self.wide_preview_off,
            sidebar_w: Some(self.sidebar_w),
            preview_w: Some(self.preview_w),
            split: Some(self.split),
            pins: self.pins.clone(),
            recent_net: self.recent_net.clone(),
            ui_scale: scale_mode(cx).manual,
            ui_scale_auto: Some(scale_mode(cx).manual.is_none()),
            recent: self.recent.iter().take(200).cloned().collect(),
            preview_bottom: self.preview_bottom,
            preview_h: Some(self.preview_h),
            sidebar_tree: self.sidebar_tree,
            rail_collapsed: self.rail_collapsed,
            per_pane: self.per_pane,
            side_tabs: [0, 1].map(|s| self.side_tabs[s].iter().map(|p| p.read(cx).path.clone()).collect()),
            side_active: self.side_active,
            window_bounds: self.last_bounds,
            maximized: self.last_maximized,
        }
    }

    /// Saves the session shortly after the last change.
    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        if !self.owner {
            return;
        }
        self._save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
            let Ok(state) = this.update(cx, |this, cx| this.session(cx)) else { return };
            cx.background_spawn(async move {
                if let Err(e) = session::save(&state) {
                    eprintln!("saving session failed: {e}");
                }
            })
            .await;
        }));
    }

    /// Opens the panes of a saved layout; `path_of` may replace a folder.
    fn open_layout(
        &mut self,
        saved: &SessionLayout,
        path_of: impl Fn(PathBuf) -> PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SplitLayout<Entity<FilePane>> {
        SplitLayout::from_saved(saved, |p| {
            let pane = self.new_pane(path_of(p.path.clone()), window, cx);
            pane.update(cx, |pane, _| pane.restore_history(&p.back, &p.forward));
            pane
        })
    }

    /// Drops the subscriptions of panes no tab holds any more.
    fn forget_closed_panes(&mut self) {
        let live: HashSet<EntityId> = self.all_panes().into_iter().map(|p| p.entity_id()).collect();
        self.pane_subs.retain(|id, _| live.contains(id));
    }

    /// The pane the toolbar, address bar and status bar act on.
    /// Debug builds: FOLDERFOX_DEBUG_OPEN=connect|cloud|menu opens that UI once
    /// after start, for headless screenshots.
    #[cfg(debug_assertions)]
    fn debug_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let Ok(what) = std::env::var("FOLDERFOX_DEBUG_OPEN") else { return };
        if DONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let pane = self.pane().clone();
        let workspace = cx.entity().downgrade();
        window.defer(cx, move |window, cx| match what.as_str() {
            "connect" => crate::connect::ask_server(pane, window, cx),
            "cloud" => crate::cloud_ui::open(Rc::new(|_, _, _| {}), window, cx),
            "update" | "update-page" => {
                crate::updater::set_offer(Some(match what.as_str() {
                    "update" => crate::updater::Offer::Ready("9.9.9".into()),
                    _ => crate::updater::Offer::Page("9.9.9".into()),
                }));
                cx.refresh_windows();
            }
            "photo" => {
                let dir = pane.read(cx).path.clone();
                let pane_weak = pane.downgrade();
                window
                    .spawn(cx, async move |cx| {
                        let files: Vec<PathBuf> = cx
                            .background_spawn(async move {
                                std::fs::read_dir(&dir)
                                    .into_iter()
                                    .flatten()
                                    .flatten()
                                    .map(|e| e.path())
                                    .collect()
                            })
                            .await;
                        let _ = cx.update(|window, cx| crate::convert_photo_ui::open(files, pane_weak, window, cx));
                    })
                    .detach();
            }
            "downloads" => {
                crate::download_list::show_samples(&pane.read(cx).path);
                window.dispatch_action(Box::new(OpenDownloads), cx);
            }
            "download" => {
                use crate::downloads::{Note, What};
                let dest = pane.read(cx).path.clone();
                let job = crate::ops::plugin_job(dest.clone());
                *job.title.lock().unwrap_or_else(|e| e.into_inner()) = "debian-13.2.0-amd64-netinst.iso".into();
                *job.current.lock().unwrap_or_else(|e| e.into_inner()) = "12.4 MB/s".into();
                job.done_bytes.store(292 << 20, std::sync::atomic::Ordering::Relaxed);
                job.total_bytes.store(680 << 20, std::sync::atomic::Ordering::Relaxed);
                cx.spawn(async move |cx| {
                    // The messages are served once the start is over.
                    cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    for (id, what) in [("photos.zip", What::Done), ("video.mp4", What::Failed("404".into()))] {
                        crate::downloads::tell(Note { id: id.into(), title: id.into(), dest: dest.clone(), what });
                    }
                })
                .detach();
            }
            // Restarts as soon as a real update has been loaded.
            "update-go" => cx
                .spawn(async move |cx| {
                    while !matches!(crate::updater::offer(), Some(crate::updater::Offer::Ready(_))) {
                        cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    }
                    cx.update(|cx| crate::updater::restart(cx))
                })
                .detach(),
            // "git:history": the Git window of the folder shown, on that tab.
            git if git.starts_with("git:") => {
                let dir = pane.read(cx).path.clone();
                crate::git_ui::debug_open(dir, git[4..].to_string(), window, cx);
            }
            page if page.starts_with("settings") => {
                // "settings1:600": the second page, scrolled down by 600.
                let (tab, scrolled) = page.trim_start_matches("settings").split_once(':').unwrap_or((&page[8..], "0"));
                let (tab, scrolled) = (tab.parse().unwrap_or(0), scrolled.parse().unwrap_or(0.));
                let _ = workspace.update(cx, |ws, cx| {
                    ws.on_open_settings(&OpenSettings, window, cx);
                    if let Some(view) = &ws.settings_view {
                        view.update(cx, |v, cx| v.show_tab(tab, scrolled, cx));
                    }
                });
            }
            // Two operations that do nothing: one ends, one stops half-way.
            "ops" => {
                for share in [100u64, 42] {
                    let dest = dirs::home_dir().unwrap_or_default();
                    let _ = ops::run_task_job(ops::JobKind::Transfer, ops::FileOp::Copy, dest, move |job| {
                        use std::sync::atomic::Ordering::Relaxed;
                        job.total_bytes.store(5 << 30, Relaxed);
                        job.done_bytes.store((5 << 30) / 100 * share, Relaxed);
                        job.total_files.store(100, Relaxed);
                        job.done_files.store(share, Relaxed);
                        while share < 100 && job.proceed() {
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                        Ok(())
                    });
                }
            }
            _ => {}
        });
    }

    pub(crate) fn pane(&self) -> &Entity<FilePane> {
        self.tabs[self.active].active()
    }

    /// The focused pane (used by the file-chooser window).
    pub fn active_pane(&self) -> Entity<FilePane> {
        self.pane().clone()
    }

    fn new_pane(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Entity<FilePane> {
        let pane = cx.new(|cx| FilePane::new(path, window, cx));
        let id = pane.entity_id();
        let focus = pane.read(cx).focus_handle();
        let subs = vec![
            cx.subscribe_in(&pane, window, |this, pane, ev: &PaneEvent, window, cx| {
                match ev {
                    PaneEvent::Listed => {
                        // New or removed subfolders show up in the tree. Only on a
                        // (re)read: forgetting re-lists the folder.
                        let path = pane.read(cx).path.clone();
                        this.tree.forget(&path);
                        cx.notify();
                        return;
                    }
                    PaneEvent::SelectionChanged => {
                        // Cursor/selection move: only refresh preview & status summary,
                        // never re-sync address bar, recent list, or session save.
                        if this.pane() == pane {
                            this.update_preview(cx);
                        }
                        cx.notify();
                        return;
                    }
                    PaneEvent::Changed => {}
                }
                if this.pane() == pane {
                    this.sync_address(window, cx);
                    this.update_preview(cx);
                    this.sync_zoom(window, cx);
                }
                let path = pane.read(cx).path.clone();
                this.remember_share(&path);
                if this.recent.first() != Some(&path) && !pane.read(cx).is_search() && !fs::is_home(&path) {
                    this.recent.retain(|p| p != &path);
                    this.recent.insert(0, path);
                    this.recent.truncate(200);
                }
                this.schedule_save(cx);
                cx.notify();
            }),
            // Clicking into a pane makes it the active side.
            cx.on_focus_in(&focus, window, move |this, window, cx| {
                this.mark_active(id, window, cx);
            }),
        ];
        self.pane_subs.insert(id, subs);
        pane
    }

    /// The user went into the pane `id` of the open tab (a click or the focus).
    fn mark_active(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let Some(leaf) = tab.layout.find(|p| p.entity_id() == id) else { return };
        if tab.layout.set_active(leaf) {
            self.update_preview(cx);
            self.schedule_save(cx);
            // Forced: on a click the address bar may still hold the focus.
            self.force_sync_address(window, cx);
            cx.notify();
        }
    }

    /// A new tab on `path` (for other views, e.g. folders from the settings).
    pub fn open_tab(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.add_tab(path, window, cx);
    }

    /// Opens one tab as described (all its panes, cursor on a file).
    fn open_spec(&mut self, spec: TabSpec, window: &mut Window, cx: &mut Context<Self>) {
        match &spec.layout {
            Some(saved) if !self.per_pane => {
                let layout = self.open_layout(saved, |p| p, window, cx);
                self.tabs.push(TabPanes::new(layout));
                self.activate(self.tabs.len() - 1, window, cx);
            }
            _ => self.add_tab(spec.left, window, cx),
        }
        if self.per_pane {
            return;
        }
        let tab = &mut self.tabs[self.active];
        tab.pinned = spec.pinned;
        tab.custom_title = spec.custom_title;
        if let Some(name) = spec.select {
            tab.active().update(cx, |p, _| p.select_name(name));
        }
    }

    /// Moves a tab into a window of its own and closes it here. A window's
    /// only tab is copied instead (closing it would leave this one empty).
    fn move_tab_to_new_window(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let spec = if self.per_pane {
            let side = self.active_side();
            let list = &self.side_tabs[side];
            let at = self.side_active[side];
            if at >= list.len() {
                return;
            }
            let spec = TabSpec::folder(list[at].read(cx).path.clone());
            if list.len() > 1 {
                self.close_side_tab(side, at, window, cx);
            }
            spec
        } else {
            if ix >= self.tabs.len() {
                return;
            }
            let spec = TabSpec::of_tab(&self.tabs[ix], cx);
            if self.tabs.len() > 1 {
                self.close_tab(ix, window, cx);
            }
            spec
        };
        open_window_tabs(vec![spec], cx);
    }

    /// Ctrl+N: another window on the current folder.
    fn on_new_window(&mut self, _: &NewWindow, _: &mut Window, cx: &mut Context<Self>) {
        let path = self.pane().read(cx).path.clone();
        open_window(vec![path], cx);
    }

    fn on_move_tab(&mut self, _: &MoveTabToNewWindow, window: &mut Window, cx: &mut Context<Self>) {
        self.move_tab_to_new_window(self.active, window, cx);
    }

    /// Drops tab `from` onto the place of tab `to`.
    fn reorder_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        self.tab_drop_indicator = None;
        let len = self.tabs.len();
        if self.per_pane || from == to || from >= len || to >= len {
            cx.notify();
            return;
        }
        let active = self.tabs[self.active].layout.first().entity_id();
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = self.tabs.iter().position(|t| t.layout.first().entity_id() == active).unwrap_or(0);
        self.schedule_save(cx);
        cx.notify();
    }

    fn open_tab_menu(&mut self, ix: usize, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let ws = cx.weak_entity();
        let is_pinned = self.tabs.get(ix).is_some_and(|t| t.pinned);
        let several = self.tabs.len() > 1 && !is_pinned;
        let can_move_left = !self.per_pane && ix > 0;
        let can_move_right = !self.per_pane && ix + 1 < self.tabs.len();
        let has_right = !self.per_pane && self.tabs.iter().skip(ix + 1).any(|t| !t.pinned);
        let can_close_others = !self.per_pane && self.tabs.iter().enumerate().any(|(i, t)| i != ix && !t.pinned);
        let has_dups = !self.per_pane && self.has_duplicate_tabs(cx);
        let has_closed = !self.closed_tabs.is_empty();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let (pin, ren, move_l, move_r, dup, to_window, close, close_others, close_right, close_dups, reopen) = (
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
            );
            menu.min_w(crate::ui::s(220.))
                .item(
                    PopupMenuItem::new(if is_pinned { tr("Открепить вкладку") } else { tr("Закрепить вкладку") })
                        .on_click(move |_, _, cx| {
                            let _ = pin.update(cx, |this, cx| this.toggle_pin_tab(ix, cx));
                        }),
                )
                .item(PopupMenuItem::new(tr("Переименовать вкладку…")).on_click(move |_, window, cx| {
                    let _ = ren.update(cx, |this, cx| this.rename_tab_dialog(ix, window, cx));
                }))
                .item(
                    PopupMenuItem::new(tr("Переместить влево"))
                        .disabled(!can_move_left)
                        .on_click(move |_, _, cx| {
                            let _ = move_l.update(cx, |this, cx| this.reorder_tab(ix, ix.saturating_sub(1), cx));
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("Переместить вправо"))
                        .disabled(!can_move_right)
                        .on_click(move |_, _, cx| {
                            let _ = move_r.update(cx, |this, cx| this.reorder_tab(ix, ix + 1, cx));
                        }),
                )
                .separator()
                .item(PopupMenuItem::new(tr("Дублировать вкладку")).on_click(move |_, window, cx| {
                    let _ = dup.update(cx, |this, cx| this.duplicate_tab(ix, window, cx));
                }))
                .item(PopupMenuItem::new(tr("В новом окне")).on_click(move |_, window, cx| {
                    let _ = to_window.update(cx, |this, cx| this.move_tab_to_new_window(ix, window, cx));
                }))
                .separator()
                .item(PopupMenuItem::new(tr("Закрыть вкладку")).disabled(!several).on_click(move |_, window, cx| {
                    let _ = close.update(cx, |this, cx| this.close_tab(ix, window, cx));
                }))
                .item(
                    PopupMenuItem::new(tr("Закрыть другие вкладки"))
                        .disabled(!can_close_others)
                        .on_click(move |_, window, cx| {
                            let _ = close_others.update(cx, |this, cx| this.close_other_tabs(ix, window, cx));
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("Закрыть вкладки справа"))
                        .disabled(!has_right)
                        .on_click(move |_, window, cx| {
                            let _ = close_right.update(cx, |this, cx| this.close_tabs_right(ix, window, cx));
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("Закрыть дубликаты вкладок"))
                        .disabled(!has_dups)
                        .on_click(move |_, window, cx| {
                            let _ = close_dups.update(cx, |this, cx| this.close_duplicate_tabs(window, cx));
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(tr("Вернуть закрытую вкладку"))
                        .disabled(!has_closed)
                        .on_click(move |_, window, cx| {
                            let _ = reopen.update(cx, |this, cx| this.on_reopen_tab(&ReopenTab, window, cx));
                        }),
                )
        });
        let sub = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.tab_menu = None;
            this.focus_active(window, cx);
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.tab_menu = Some(TabMenu { menu, pos: at, _sub: sub });
        cx.notify();
    }

    /// Right-click on Back / Forward: a compact popup of recent history
    /// folders; clicking an entry jumps that many steps and closes the menu.
    fn open_history_menu(&mut self, forward: bool, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        let entries = {
            let p = pane.read(cx);
            if forward { p.forward_history() } else { p.back_history() }
        };
        if entries.is_empty() {
            return;
        }
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.min_w(crate::ui::s(340.)).max_w(crate::ui::s(520.));
            for (ix, path) in entries.iter().enumerate() {
                let name: SharedString = fs::shown_name(path).into();
                let full: SharedString = path.to_string_lossy().into_owned().into();
                let pane = pane.clone();
                let steps = ix + 1;
                let item = PopupMenuItem::element(move |_, cx| {
                    let theme = cx.theme();
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            Icon::new(Lucide::Folder)
                                .size(crate::ui::s(14.))
                                .flex_shrink_0()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            v_flex()
                                .min_w_0()
                                .child(div().text_sm().truncate().child(name.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .truncate()
                                        .child(full.clone()),
                                ),
                        )
                })
                .on_click(move |_, window, cx| {
                    let _ = pane.update(cx, |p, cx| {
                        p.clear_filter_now(window, cx);
                        if forward { p.jump_forward(steps, cx); } else { p.jump_back(steps, cx); }
                        p.focus(window, cx);
                    });
                });
                menu = menu.item(item);
            }
            menu
        });
        let sub = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.history_menu = None;
            this.focus_active(window, cx);
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.tab_menu = None;
        self.history_menu = Some(HistoryMenu { menu, pos: at, _sub: sub });
        cx.notify();
    }

    fn open_side_tab_menu(&mut self, side: usize, ix: usize, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let ws = cx.weak_entity();
        let len = self.side_tabs[side].len();
        let several = len > 1;
        let has_right = ix + 1 < len;
        let has_closed = !self.closed_tabs.is_empty();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let (dup, close, close_others, close_right, reopen) =
                (ws.clone(), ws.clone(), ws.clone(), ws.clone(), ws.clone());
            menu.min_w(crate::ui::s(220.))
                .item(PopupMenuItem::new(tr("Дублировать вкладку")).on_click(move |_, window, cx| {
                    let _ = dup.update(cx, |this, cx| {
                        if let Some(p) = this.side_tabs[side].get(ix) {
                            let path = p.read(cx).path.clone();
                            let pane = this.new_pane(path, window, cx);
                            this.side_tabs[side].push(pane);
                            this.side_active[side] = this.side_tabs[side].len() - 1;
                            this.sync_sides();
                            this.activate(0, window, cx);
                        }
                    });
                }))
                .separator()
                .item(PopupMenuItem::new(tr("Закрыть вкладку")).disabled(!several).on_click(move |_, window, cx| {
                    let _ = close.update(cx, |this, cx| this.close_side_tab(side, ix, window, cx));
                }))
                .item(
                    PopupMenuItem::new(tr("Закрыть другие вкладки"))
                        .disabled(!several)
                        .on_click(move |_, window, cx| {
                            let _ = close_others.update(cx, |this, cx| {
                                if this.side_tabs[side].len() <= 1 || ix >= this.side_tabs[side].len() {
                                    return;
                                }
                                for i in (0..this.side_tabs[side].len()).rev() {
                                    if i != ix {
                                        let removed = this.side_tabs[side].remove(i);
                                        this.push_closed_tab(TabSpec {
                                            left: removed.read(cx).path.clone(),
                                            ..TabSpec::default()
                                        });
                                    }
                                }
                                this.side_active[side] = 0;
                                this.forget_closed_panes();
                                this.sync_sides();
                                this.activate(0, window, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("Закрыть вкладки справа"))
                        .disabled(!has_right)
                        .on_click(move |_, window, cx| {
                            let _ = close_right.update(cx, |this, cx| {
                                while this.side_tabs[side].len() > ix + 1 {
                                    let removed = this.side_tabs[side].pop().unwrap();
                                    this.push_closed_tab(TabSpec {
                                        left: removed.read(cx).path.clone(),
                                        ..TabSpec::default()
                                    });
                                }
                                this.side_active[side] = this.side_active[side].min(this.side_tabs[side].len().saturating_sub(1));
                                this.forget_closed_panes();
                                this.sync_sides();
                                this.activate(0, window, cx);
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(tr("Вернуть закрытую вкладку"))
                        .disabled(!has_closed)
                        .on_click(move |_, window, cx| {
                            let _ = reopen.update(cx, |this, cx| this.on_reopen_tab(&ReopenTab, window, cx));
                        }),
                )
        });
        let sub = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.tab_menu = None;
            this.focus_active(window, cx);
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.tab_menu = Some(TabMenu { menu, pos: at, _sub: sub });
        cx.notify();
    }

    fn toggle_pin_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.per_pane || ix >= self.tabs.len() {
            return;
        }
        let now_pinned = !self.tabs[ix].pinned;
        self.tabs[ix].pinned = now_pinned;
        let active_id = self.tabs.get(self.active).map(|t| t.layout.first().entity_id());
        let tab = self.tabs.remove(ix);
        let pinned_count = self.tabs.iter().filter(|t| t.pinned).count();
        let target = if now_pinned { pinned_count } else { pinned_count };
        self.tabs.insert(target, tab);
        if let Some(id) = active_id
            && let Some(pos) = self.tabs.iter().position(|t| t.layout.first().entity_id() == id)
        {
            self.active = pos;
        }
        self.schedule_save(cx);
        cx.notify();
    }

    fn rename_tab_dialog(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else { return };
        let initial = tab.custom_title.clone().unwrap_or_else(|| tab.display_title(cx));
        let ws = cx.weak_entity();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial).placeholder(tr("Оставьте пустым для имени папки")));
        let input_focus = input.clone();
        let first_render = Cell::new(true);
        window.open_centered(cx, move |d, window, cx| {
            let ws_ok = ws.clone();
            let input_ok = input.clone();
            let input_enter = input.clone();
            let ws_enter = ws.clone();
            let ws_dialog = ws.clone();
            let input_dialog = input.clone();
            if first_render.replace(false) {
                input_focus.update(cx, |s, cx| s.focus(window, cx));
            }
            d.title(tr("Переименовать вкладку"))
                .w(crate::ui::s(400.))
                .on_ok(move |_, w, cx| {
                    let raw = input_dialog.read(cx).value().trim().to_string();
                    let title = tab_custom_title(&raw);
                    let _ = ws_dialog.update(cx, |this, cx| {
                        if let Some(t) = this.tabs.get_mut(ix) {
                            t.custom_title = title;
                            this.schedule_save(cx);
                            cx.notify();
                        }
                    });
                    w.close_dialog(cx);
                    false
                })
                .child(
                    v_flex()
                        .gap_2()
                        .child(Input::new(&input))
                        .on_key_down(move |ev, w, cx| {
                            if ev.keystroke.key == "enter" {
                                let raw = input_enter.read(cx).value().trim().to_string();
                                let title = tab_custom_title(&raw);
                                let _ = ws_enter.update(cx, |this, cx| {
                                    if let Some(t) = this.tabs.get_mut(ix) {
                                        t.custom_title = title;
                                        this.schedule_save(cx);
                                        cx.notify();
                                    }
                                });
                                w.close_dialog(cx);
                                cx.stop_propagation();
                            }
                        }),
                )
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("tab-ren-cancel")
                                .label(tr("Отмена"))
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("tab-ren-ok")
                                .primary()
                                .label(tr("Сохранить"))
                                .on_click(move |_, w, cx| {
                                    let raw = input_ok.read(cx).value().trim().to_string();
                                    let title = tab_custom_title(&raw);
                                    let _ = ws_ok.update(cx, |this, cx| {
                                        if let Some(t) = this.tabs.get_mut(ix) {
                                            t.custom_title = title;
                                            this.schedule_save(cx);
                                            cx.notify();
                                        }
                                    });
                                    w.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    fn open_tab_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open_items: Vec<(usize, String, String, bool)> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, t)| {
                let title = t.display_title(cx);
                let path = t.active().read(cx).path.to_string_lossy().into_owned();
                (ix, title, path, t.pinned)
            })
            .collect();
        let closed_items: Vec<(usize, String, String)> = self
            .closed_tabs
            .iter()
            .enumerate()
            .rev()
            .map(|(ix, spec)| {
                let title = spec
                    .custom_title
                    .clone()
                    .unwrap_or_else(|| fs::display_name(&spec.left));
                let path = spec.left.to_string_lossy().into_owned();
                (ix, title, path)
            })
            .collect();
        let ws = cx.weak_entity();
        let view = cx.new(|cx| TabSearchView::new(open_items, closed_items, ws, window, cx));
        let input = view.read(cx).input.clone();
        let first_render = Cell::new(true);
        window.open_centered(cx, move |d, window, cx| {
            if first_render.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            let view_ok = view.clone();
            d.title(tr("Поиск по вкладкам"))
                .w(crate::ui::s(480.))
                .child(view.clone())
                .on_ok(move |_, window, cx| {
                    let _ = view_ok.update(cx, |v, cx| {
                        v.accept_top(window, cx);
                    });
                    false
                })
        });
    }

    fn duplicate_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else { return };
        if self.per_pane {
            let path = tab.active().read(cx).path.clone();
            self.add_tab(path, window, cx);
        } else {
            let spec = TabSpec::of_tab(tab, cx);
            self.open_spec(spec, window, cx);
        }
    }

    fn close_other_tabs(&mut self, keep: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane || self.tabs.len() <= 1 || keep >= self.tabs.len() {
            return;
        }
        let keep_id = self.tabs[keep].layout.first().entity_id();
        for i in (0..self.tabs.len()).rev() {
            if i != keep && !self.tabs[i].pinned {
                let removed = self.tabs.remove(i);
                self.push_closed_tab(TabSpec::of_tab(&removed, cx));
            }
        }
        self.forget_closed_panes();
        let next = self.tabs.iter().position(|t| t.layout.first().entity_id() == keep_id).unwrap_or(0);
        self.activate(next, window, cx);
    }

    fn close_tabs_right(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane || ix + 1 >= self.tabs.len() {
            return;
        }
        for i in (ix + 1..self.tabs.len()).rev() {
            if !self.tabs[i].pinned {
                let removed = self.tabs.remove(i);
                self.push_closed_tab(TabSpec::of_tab(&removed, cx));
            }
        }
        self.forget_closed_panes();
        let next = self.active.min(self.tabs.len().saturating_sub(1));
        self.activate(next, window, cx);
    }

    fn has_duplicate_tabs(&self, cx: &App) -> bool {
        let mut seen = std::collections::HashSet::new();
        for (i, t) in self.tabs.iter().enumerate() {
            let p = t.active().read(cx).path.clone();
            if !seen.insert(p) && !t.pinned && i != self.active {
                return true;
            }
        }
        false
    }

    fn close_duplicate_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane || self.tabs.len() <= 1 {
            return;
        }
        let active_id = self.tabs[self.active].layout.first().entity_id();
        let mut seen = std::collections::HashSet::new();
        let mut keep = vec![true; self.tabs.len()];
        // Pinned tabs and the active tab always stay; among unpinned duplicates keep the first.
        for (i, t) in self.tabs.iter().enumerate() {
            let p = t.active().read(cx).path.clone();
            if t.pinned || i == self.active {
                seen.insert(p);
            }
        }
        for (i, t) in self.tabs.iter().enumerate() {
            if t.pinned || i == self.active {
                continue;
            }
            let p = t.active().read(cx).path.clone();
            if !seen.insert(p) {
                keep[i] = false;
            }
        }
        for i in (0..self.tabs.len()).rev() {
            if !keep[i] {
                let removed = self.tabs.remove(i);
                self.push_closed_tab(TabSpec::of_tab(&removed, cx));
            }
        }
        self.forget_closed_panes();
        let next = self.tabs.iter().position(|t| t.layout.first().entity_id() == active_id).unwrap_or(0);
        self.activate(next, window, cx);
    }

    /// Splits the active pane in the current tab along `axis` (Horizontal = side-by-side,
    /// Vertical = stacked), opening `path` in the newly created leaf. False when the window has
    /// tabs on each side or the pane is nested too deep to split.
    pub(crate) fn split_active_pane(
        &mut self,
        axis: folderfox_core::split_tree::SplitAxis,
        path: PathBuf,
        first_side: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.per_pane {
            return false;
        }
        let new_pane = self.new_pane(path, window, cx);
        let layout = &mut self.tabs[self.active].layout;
        let Some(id) = layout.split(layout.active_id(), axis, new_pane, first_side) else {
            self.forget_closed_panes();
            return false;
        };
        layout.set_dual_ratio(self.split);
        layout.set_active(id);
        self.activate(self.active, window, cx);
        true
    }

    fn activate_split_pane(&mut self, id: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let layout = &mut self.tabs[self.active].layout;
        if layout.get(id).is_some() {
            layout.set_active(id);
            self.activate(self.active, window, cx);
        }
    }

    /// Closes one pane of the open tab; the last one stays.
    fn close_split_pane(&mut self, id: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        // With tabs on each side both sides always have a pane.
        if self.per_pane || !self.tabs[self.active].layout.close(id) {
            return;
        }
        self.forget_closed_panes();
        self.activate(self.active, window, cx);
        self.force_sync_address(window, cx);
    }

    fn drop_tab_into_split(
        &mut self,
        dragged_ix: usize,
        axis: folderfox_core::split_tree::SplitAxis,
        first_side: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.per_pane || dragged_ix >= self.tabs.len() {
            return;
        }
        let path = self.tabs[dragged_ix].active().read(cx).path.clone();
        let should_close = dragged_ix != self.active && self.tabs.len() > 1 && !self.tabs[dragged_ix].pinned;
        if self.split_active_pane(axis, path, first_side, window, cx) && should_close {
            let active_id = self.tabs[self.active].layout.first().entity_id();
            if dragged_ix < self.tabs.len() {
                self.tabs.remove(dragged_ix);
                self.forget_closed_panes();
                self.active = self.tabs.iter().position(|t| t.layout.first().entity_id() == active_id).unwrap_or(0);
            }
        }
        cx.notify();
    }

    fn on_open_in_new_tab(&mut self, _: &OpenInNewTab, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        let mut dirs: Vec<PathBuf> = {
            let p = pane.read(cx);
            p.selected_entries().into_iter().filter(|e| e.is_dir).map(|e| p.entry_path(e)).collect()
        };
        if dirs.is_empty() {
            dirs.push(pane.read(cx).path.clone());
        }
        dirs.truncate(12);
        for dir in dirs {
            self.add_tab(dir, window, cx);
        }
    }

    fn on_swap_panes(&mut self, _: &SwapPanes, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane {
            self.side_tabs.swap(0, 1);
            self.side_active.swap(0, 1);
            self.sync_sides();
        } else if !self.tabs[self.active].layout.swap() {
            return;
        }
        self.focus_active(window, cx);
        self.force_sync_address(window, cx);
        self.update_preview(cx);
        self.schedule_save(cx);
        cx.notify();
    }

    fn on_sync_other_pane(&mut self, _: &SyncOtherPane, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.pane().read(cx).path.clone();
        if !self.tabs[self.active].layout.is_split() {
            self.on_toggle_dual(&ToggleDual, window, cx);
        }
        let Some(other) = self.tabs[self.active].inactive().cloned() else { return };
        other.update(cx, |p, cx| p.navigate(path, window, cx));
        self.schedule_save(cx);
        cx.notify();
    }

    fn on_open_in_other_pane(&mut self, _: &OpenInOtherPane, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        let target = {
            let p = pane.read(cx);
            p.selected_entries()
                .into_iter()
                .find(|e| e.is_dir)
                .map(|e| p.entry_path(e))
                .unwrap_or_else(|| p.path.clone())
        };
        if !self.tabs[self.active].layout.is_split() {
            self.on_toggle_dual(&ToggleDual, window, cx);
        }
        let Some(other) = self.tabs[self.active].inactive().cloned() else { return };
        other.update(cx, |p, cx| p.navigate(target, window, cx));
        self.schedule_save(cx);
        cx.notify();
    }

    fn add_tab(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.new_pane(path, window, cx);
        if self.per_pane {
            let side = self.active_side();
            self.side_tabs[side].push(pane);
            self.side_active[side] = self.side_tabs[side].len() - 1;
            self.sync_sides();
            self.activate(0, window, cx);
            return;
        }
        self.tabs.push(TabPanes::new(SplitLayout::single(pane)));
        self.activate(self.tabs.len() - 1, window, cx);
    }

    /// 0 = left, 1 = right.
    fn active_side(&self) -> usize {
        usize::from(self.tabs[self.active].layout.right_active())
    }

    /// Per-pane tabs: shows the open tab of each side.
    fn sync_sides(&mut self) {
        self.show_sides(self.tabs.get(self.active).is_some_and(|t| t.layout.right_active()));
    }

    /// Like `sync_sides`, and says which side is the active one.
    fn show_sides(&mut self, right_active: bool) {
        if self.side_tabs[0].is_empty() || self.side_tabs[1].is_empty() {
            return;
        }
        let pick = |side: &Vec<Entity<FilePane>>, ix: usize| side[ix.min(side.len().saturating_sub(1))].clone();
        let left = pick(&self.side_tabs[0], self.side_active[0]);
        let right = pick(&self.side_tabs[1], self.side_active[1]);
        self.tabs = vec![TabPanes::new(SplitLayout::dual(left, right, right_active, self.split))];
        self.active = 0;
    }

    /// Switches between tabs for the whole window and tabs of each pane.
    fn set_per_pane(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if on == self.per_pane {
            return;
        }
        if on {
            // Every tab's first pane goes left, all others go right.
            let current = self.active;
            let lefts: Vec<_> = self.tabs.iter().map(|t| t.layout.first().clone()).collect();
            let mut rights: Vec<_> =
                self.tabs.iter().flat_map(|t| t.layout.all_panes().into_iter().skip(1).cloned()).collect();
            // On the right: the active pane, or the one it works with.
            let tab = &self.tabs[current];
            let shown = if tab.layout.right_active() { Some(tab.active().clone()) } else { tab.inactive().cloned() };
            let right_ix = rights.iter().position(|p| Some(p) == shown.as_ref()).unwrap_or(0);
            if rights.is_empty() {
                let path = self.tabs[current].layout.first().read(cx).path.clone();
                rights.push(self.new_pane(path, window, cx));
            }
            self.side_tabs = [lefts, rights];
            self.side_active = [current, right_ix];
            self.per_pane = true;
            self.sync_sides();
        } else {
            // Tab i pairs the i-th left and right panes.
            let [lefts, rights] = std::mem::take(&mut self.side_tabs);
            let right_active = self.tabs[0].layout.right_active();
            let n = lefts.len().max(rights.len());
            let (mut l, mut r) = (lefts.into_iter(), rights.into_iter());
            let active = self.side_active[0].min(n.saturating_sub(1));
            let mut tabs = Vec::new();
            for ix in 0..n {
                tabs.push(TabPanes::new(match (l.next(), r.next()) {
                    (Some(left), Some(right)) => SplitLayout::dual(left, right, right_active && ix == active, self.split),
                    (Some(only), None) | (None, Some(only)) => SplitLayout::single(only),
                    (None, None) => break,
                }));
            }
            self.tabs = tabs;
            self.active = active;
            self.per_pane = false;
        }
        self.forget_closed_panes();
        self.schedule_save(cx);
        self.activate(self.active, window, cx);
    }

    /// Per-pane tabs: opens tab `ix` of `side`.
    fn activate_side(&mut self, side: usize, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.side_active[side] = ix.min(self.side_tabs[side].len().saturating_sub(1));
        self.show_sides(side == 1);
        self.activate(0, window, cx);
    }

    fn close_side_tab(&mut self, side: usize, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (removed, new_len) = {
            let list = &mut self.side_tabs[side];
            if list.len() <= 1 || ix >= list.len() {
                return;
            }
            let r = list.remove(ix);
            (r, list.len())
        };
        self.push_closed_tab(TabSpec::folder(removed.read(cx).path.clone()));
        let active = &mut self.side_active[side];
        if *active > ix || *active == new_len {
            *active = active.saturating_sub(1);
        }
        self.sync_sides();
        self.forget_closed_panes();
        self.activate(0, window, cx);
    }

    pub(crate) fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        pane.update(cx, |pane, cx| pane.focus(window, cx));
    }

    /// One pane <-> two side by side. A tab with more panes goes back to one.
    fn on_toggle_dual(&mut self, _: &ToggleDual, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane {
            // One pane again: back to tabs for the whole window first.
            self.set_per_pane(false, window, cx);
        }
        let ix = self.active;
        if self.tabs[ix].layout.is_split() {
            self.tabs[ix].layout.keep_first();
            self.forget_closed_panes();
        } else {
            let path = self.pane().read(cx).path.clone();
            let pane = self.new_pane(path, window, cx);
            let layout = &mut self.tabs[ix].layout;
            layout.split(layout.active_id(), folderfox_core::split_tree::SplitAxis::Horizontal, pane, false);
            layout.set_dual_ratio(self.split);
        }
        self.schedule_save(cx);
        self.focus_active(window, cx);
        self.force_sync_address(window, cx);
        cx.notify();
    }

    /// The next pane in tree order (the other one of two).
    fn on_switch_side(&mut self, _: &SwitchSide, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs[self.active].layout.next(true) {
            self.update_preview(cx);
            self.schedule_save(cx);
            self.focus_active(window, cx);
            self.force_sync_address(window, cx);
            cx.notify();
        } else {
            self.focus_active(window, cx);
        }
    }

    fn on_switch_side_prev(&mut self, _: &SwitchSidePrev, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs[self.active].layout.next(false) {
            self.update_preview(cx);
            self.schedule_save(cx);
            self.focus_active(window, cx);
            self.force_sync_address(window, cx);
            cx.notify();
        } else {
            self.focus_active(window, cx);
        }
    }

    /// F5: copy to the other pane in dual mode, refresh otherwise.
    fn on_copy_or_refresh(&mut self, _: &CopyOrRefresh, _: &mut Window, cx: &mut Context<Self>) {
        if !self.transfer(ops::FileOp::Copy, cx) {
            self.pane().update(cx, |pane, cx| pane.reload(cx));
        }
    }

    /// F6: move to the other pane in dual mode.
    fn on_move_to_other(&mut self, _: &MoveToOther, _: &mut Window, cx: &mut Context<Self>) {
        self.transfer(ops::FileOp::Move, cx);
    }

    /// Copies or moves the active pane's selection into the other pane's
    /// folder. Returns false when there is no other pane.
    fn transfer(&mut self, op: ops::FileOp, cx: &mut Context<Self>) -> bool {
        let tab = &self.tabs[self.active];
        let Some(other) = tab.inactive() else { return false };
        let dest = other.read(cx).path.clone();
        if fs::is_home(&dest) || crate::gvfs::is_uri(&dest) {
            // Nothing to copy into; F5 still means "refresh" for the user.
            return false;
        }
        let source = tab.active().read(cx);
        let paths = source.selected_paths();
        // Moving into the same folder does nothing; a copy there makes "- Copy".
        if !paths.is_empty() && !(op == ops::FileOp::Move && source.path == dest) {
            drop(ops::run(op, paths, Some(dest)));
        }
        true
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        self.active = ix.min(self.tabs.len().saturating_sub(1));
        self.update_preview(cx);
        self.schedule_save(cx);
        self.sync_address(window, cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    fn push_closed_tab(&mut self, spec: TabSpec) {
        self.closed_tabs.push(spec);
        if self.closed_tabs.len() > RECENT_CLOSED_MAX {
            let extra = self.closed_tabs.len() - RECENT_CLOSED_MAX;
            self.closed_tabs.drain(..extra);
        }
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 || ix >= self.tabs.len() || self.tabs[ix].pinned {
            return;
        }
        let removed = self.tabs.remove(ix);
        self.push_closed_tab(TabSpec::of_tab(&removed, cx));
        self.forget_closed_panes();
        let next = if self.active > ix || self.active == self.tabs.len() {
            self.active.saturating_sub(1)
        } else {
            self.active
        };
        self.activate(next, window, cx);
    }

    fn on_reopen_tab(&mut self, _: &ReopenTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(spec) = self.closed_tabs.pop() {
            self.open_spec(spec, window, cx);
        }
    }

    fn sync_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Don't overwrite what the user is typing (the watcher reloads often).
        if self.address.focus_handle(cx).is_focused(window) {
            return;
        }
        self.force_sync_address(window, cx);
    }

    fn force_sync_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.pane().read(cx).path.clone();
        if self.crumbs_path.as_deref() != Some(path.as_path()) {
            self.crumbs_path = Some(path.clone());
            self.crumbs_scroll.set_offset(point(px(0.), px(0.)));
        }
        // The start page has no path to type.
        let text = if fs::is_home(&path) { String::new() } else { path.to_string_lossy().into_owned() };
        if self.address.read(cx).value().as_str() != text {
            self.address.update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }

    fn on_address_event(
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
                // Virtual URIs resolve immediately without filesystem I/O.
                let path = expand_home(&expanded);
                if crate::gvfs::is_uri(&path) || crate::cloud_vfs::is_cloud(&path) {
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

    pub(crate) fn navigate(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.pane().update(cx, |pane, cx| pane.navigate(path, window, cx));
    }

    fn on_new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.pane().read(cx).path.clone();
        // One list of the downloads is enough.
        let path = if crate::downloads_ui::is_page(&path) { start_path() } else { path };
        self.add_tab(path, window, cx);
        self.open_wide_dual(window, cx);
    }

    fn on_open_disk_usage(&mut self, _: &OpenDiskUsage, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.pane().read(cx).path.clone();
        let page = if dir.is_dir() { crate::disk_usage::page_of_root(&dir) } else { PathBuf::from(crate::disk_usage::URI) };
        self.add_tab(page, window, cx);
    }

    /// The tab with the downloads; the one that is open already, if any.
    pub(crate) fn on_open_downloads(&mut self, _: &OpenDownloads, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::settings::General::get(cx).ui.downloads_tab {
            return;
        }
        let open = |t: &TabPanes| crate::downloads_ui::is_page(&t.active().read(cx).path);
        match self.tabs.iter().position(open) {
            Some(ix) => self.activate(ix, window, cx),
            None => self.add_tab(PathBuf::from(crate::downloads_ui::URI), window, cx),
        }
    }

    fn on_open_shelf(&mut self, _: &OpenShelf, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.pane().read(cx).path.clone();
        crate::shelf::open(dir, window, cx);
    }

    fn on_open_organizer(&mut self, _: &OpenOrganizer, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.pane().read(cx).path.clone();
        crate::organizer::open(dir, window, cx);
    }

    fn on_open_git(&mut self, _: &OpenGitPanel, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.pane().read(cx).path.clone();
        crate::git_ui::open(dir, window, cx);
    }

    fn on_open_clouds(&mut self, _: &OpenCloudManager, window: &mut Window, cx: &mut Context<Self>) {
        self.open_cloud_dialog(window, cx);
    }

    /// The add/remove dialog for cloud accounts; an account clicked there opens in the pane.
    fn open_cloud_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        crate::cloud_ui::open(
            Rc::new(move |path, window, cx| pane.update(cx, |p, cx| p.navigate(path, window, cx))),
            window,
            cx,
        );
    }

    fn on_open_localsend(&mut self, _: &OpenLocalSend, window: &mut Window, cx: &mut Context<Self>) {
        let sel = self.pane().read(cx).selected_paths();
        crate::localsend_ui::open(sel, window, cx);
    }

    fn on_close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane {
            let side = self.active_side();
            self.close_side_tab(side, self.side_active[side], window, cx);
            return;
        }
        self.close_tab(self.active, window, cx);
    }

    fn on_next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane {
            let side = self.active_side();
            let n = self.side_tabs[side].len();
            self.activate_side(side, (self.side_active[side] + 1) % n, window, cx);
            return;
        }
        self.activate((self.active + 1) % self.tabs.len(), window, cx);
    }

    fn on_prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane {
            let side = self.active_side();
            let n = self.side_tabs[side].len();
            self.activate_side(side, (self.side_active[side] + n - 1) % n, window, cx);
            return;
        }
        let n = self.tabs.len();
        self.activate((self.active + n - 1) % n, window, cx);
    }

    /// `/` in the list: type a path. On Linux the address bar starts with
    /// "/", elsewhere it takes the whole path selected.
    fn on_type_path(&mut self, _: &TypePath, window: &mut Window, cx: &mut Context<Self>) {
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
    fn clear_suggestions(&mut self) {
        self.suggest.clear();
        self.suggest_ix = None;
        // A listing still running must not bring the popup back.
        self._suggest_task = None;
    }

    fn leave_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address_editing = false;
        self.clear_suggestions();
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Folders under what is typed: the parent of the last segment, those
    /// starting with it first.
    fn update_suggestions(&mut self, text: String, cx: &mut Context<Self>) {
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
    fn accept_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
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

    fn on_address_complete(&mut self, _: &AddressComplete, window: &mut Window, cx: &mut Context<Self>) {
        if !self.suggest.is_empty() && self.accept_suggestion(window, cx) {
            self.suggest_ix = None;
            cx.notify();
        }
    }

    fn on_address_complete_prev(&mut self, _: &AddressCompletePrev, _: &mut Window, cx: &mut Context<Self>) {
        if !self.suggest.is_empty() {
            let n = self.suggest.len();
            self.suggest_ix = Some(self.suggest_ix.map_or(n - 1, |i| (i + n - 1) % n));
            cx.notify();
        }
    }

    /// Keys in the address bar before the input sees them: Esc leaves,
    /// arrows move through the completions. Tab is handled via the `AddressBar`
    /// action binding (actions run before `capture_key_down` in GPUI).
    fn on_address_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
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

    fn on_focus_address(&mut self, _: &FocusAddress, window: &mut Window, cx: &mut Context<Self>) {
        self.address_editing = true;
        self.force_sync_address(window, cx);
        self.address.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// `Ctrl+Shift+L`: open the path copied to the clipboard. A folder opens
    /// in the active pane; a file opens its parent folder with the file
    /// selected. Local existence checks run off the UI thread.
    fn on_goto_clipboard_path(&mut self, _: &GoToClipboardPath, window: &mut Window, cx: &mut Context<Self>) {
        let Some(raw) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            window.push_notification(tr("В буфере обмена нет пути"), cx);
            return;
        };
        let Some(path) = parse_clipboard_path(&raw) else {
            window.push_notification(tr("В буфере обмена нет пути"), cx);
            return;
        };
        // Virtual folders, cloud locations and GVfs URIs resolve themselves;
        // opening them works like the address bar's URI branch.
        if crate::gvfs::is_uri(&path) || crate::cloud_vfs::is_cloud(&path) {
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

    /// Starts loading the small folder summary used by tab and breadcrumb
    /// hover cards, unless it is cached or already in flight.
    fn prefetch_folder_summary(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.hover_summaries.contains_key(&path) {
            return;
        }
        if self.hover_summaries.len() >= 512 {
            self.hover_summaries.clear();
        }
        self.hover_summaries.insert(path.clone(), FolderSummaryState::Loading);
        cx.spawn(async move |this, cx| {
            let probe = path.clone();
            let summary = cx.background_spawn(async move { measure_folder_summary(&probe) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.hover_summaries.get(&path) == Some(&FolderSummaryState::Loading) {
                    let state = summary
                        .map(FolderSummaryState::Ready)
                        .unwrap_or(FolderSummaryState::Unavailable);
                    this.hover_summaries.insert(path, state);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn on_focus_next_region(&mut self, _: &FocusNextRegion, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_focus_region(true, window, cx);
    }

    fn on_focus_prev_region(&mut self, _: &FocusPrevRegion, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_focus_region(false, window, cx);
    }

    /// Cycles keyboard focus predictably across visible UI regions (`Ctrl+F6` / `Ctrl+Shift+F6`):
    /// Sidebar -> every pane in tree order -> Preview (if open) -> Address bar.
    fn cycle_focus_region(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Region {
            Sidebar,
            Pane(PaneId),
            Preview,
            Address,
        }
        let ui = crate::settings::General::get(cx).ui;
        let width = f32::from(window.viewport_size().width) / crate::ui::scale();
        let tab = &self.tabs[self.active];
        let lists = tab.layout.columns() as f32;
        let need = lists * PANE_MIN_W + (lists - 1.) * SPLITTER_W;
        let sidebar_on = ui.show_sidebar && !self.focus_mode;
        let preview_right = self.preview.is_some() && !self.preview_bottom;
        let preview_w = if preview_right { self.preview_w + SPLITTER_W } else { 0. };
        let narrow = width < 720. || (sidebar_on && width - (self.sidebar_w + SPLITTER_W) - preview_w < need);
        let effective_rail = self.rail_collapsed || narrow;

        let mut regions = Vec::with_capacity(5);
        if sidebar_on && !effective_rail {
            regions.push(Region::Sidebar);
        }
        regions.extend(tab.layout.ids().into_iter().map(Region::Pane));
        if self.preview.is_some() && !self.focus_mode {
            regions.push(Region::Preview);
        }
        regions.push(Region::Address);

        let cur_ix = regions.iter().position(|r| match r {
            Region::Sidebar => self.sidebar_focus.is_focused(window),
            Region::Pane(id) => tab.layout.get(*id).is_some_and(|p| p.read(cx).focus_handle().is_focused(window)),
            Region::Preview => self.preview.as_ref().is_some_and(|p| p.read(cx).focus_handle().is_focused(window)),
            Region::Address => self.address_editing && self.address.focus_handle(cx).is_focused(window),
        });
        let Some(next_ix) = cycle_region_index(cur_ix, regions.len(), forward) else {
            return;
        };
        let target = regions[next_ix];
        if target != Region::Address && self.address_editing {
            self.address_editing = false;
            self.clear_suggestions();
        }
        match target {
            Region::Sidebar => self.sidebar_focus.focus(window, cx),
            Region::Pane(id) => {
                self.tabs[self.active].layout.set_active(id);
                self.focus_active(window, cx);
                self.update_preview(cx);
                self.force_sync_address(window, cx);
            }
            Region::Preview => {
                if let Some(preview) = self.preview.clone() {
                    preview.read(cx).focus_handle().focus(window, cx);
                }
            }
            Region::Address => {
                self.on_focus_address(&FocusAddress, window, cx);
                return;
            }
        }
        cx.notify();
    }

    /// Dev builds only: regenerates the test sandbox and opens it.
    fn on_create_test_data(&mut self, _: &CreateTestData, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(feature = "dev")]
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_spawn(async move { crate::devdata::generate(&crate::devdata::default_root()) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match res {
                Ok(dir) => {
                    this.navigate(dir, window, cx);
                    window.push_notification(tr("Тестовые данные созданы"), cx);
                }
                Err(e) => window.push_notification(trf("Тестовые данные: {}", &[&crate::i18n::say(&e)]), cx),
            });
        })
        .detach();
        #[cfg(not(feature = "dev"))]
        let _ = (window, cx);
    }

    fn on_open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_view.is_some() {
            self.close_settings(window, cx);
            return;
        }
        let ws = cx.entity().downgrade();
        let view = cx.new(|cx| SettingsView::new(ws, window, cx));
        self.settings_view = Some(view);
        cx.notify();
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_view.take().is_some() {
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    fn on_focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        // Shown while used even when hidden in the settings.
        self.search_open = true;
        cx.notify();
        self.search.update(cx, |input, cx| input.focus(window, cx));
    }

    fn on_focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        let filter = pane.update(cx, |p, cx| {
            p.filter_open = true;
            cx.notify();
            p.filter.clone()
        });
        cx.notify();
        filter.update(cx, |input, cx| input.focus(window, cx));
    }

    fn arm_spring_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.spring_tab == Some(ix) {
            return;
        }
        self.spring_tab = Some(ix);
        self.spring_crumb = None;
        self.spring_side = None;
        self.spring_tree = None;
        self._spring_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if cx.has_active_drag() && this.spring_tab == Some(ix) && ix < this.tabs.len() {
                    this.spring_tab = None;
                    this._spring_task = None;
                    this.settings_view = None;
                    this.activate(ix, window, cx);
                } else if this.spring_tab == Some(ix) {
                    this.spring_tab = None;
                    this._spring_task = None;
                }
            });
        }));
    }

    fn arm_spring_crumb(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.spring_crumb.as_ref() == Some(&path) {
            return;
        }
        self.spring_crumb = Some(path.clone());
        self.spring_tab = None;
        self.spring_side = None;
        self.spring_tree = None;
        self._spring_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if cx.has_active_drag() && this.spring_crumb.as_ref() == Some(&path) {
                    this.spring_crumb = None;
                    this._spring_task = None;
                    this.navigate(path, window, cx);
                } else if this.spring_crumb.as_ref() == Some(&path) {
                    this.spring_crumb = None;
                    this._spring_task = None;
                }
            });
        }));
    }

    fn arm_spring_side(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.spring_side.as_ref() == Some(&path) {
            return;
        }
        self.spring_side = Some(path.clone());
        self.spring_tab = None;
        self.spring_crumb = None;
        self.spring_tree = None;
        self._spring_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if cx.has_active_drag() && this.spring_side.as_ref() == Some(&path) {
                    this.spring_side = None;
                    this._spring_task = None;
                    this.navigate(path, window, cx);
                } else if this.spring_side.as_ref() == Some(&path) {
                    this.spring_side = None;
                    this._spring_task = None;
                }
            });
        }));
    }

    fn arm_spring_tree(&mut self, path: PathBuf, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.spring_tree.as_ref() == Some(&path) {
            return;
        }
        self.spring_tree = Some(path.clone());
        self.spring_tab = None;
        self.spring_crumb = None;
        self.spring_side = None;
        self._spring_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if cx.has_active_drag() && this.spring_tree.as_ref() == Some(&path) {
                    this.spring_tree = None;
                    this._spring_task = None;
                    if !open {
                        this.tree.toggle(&path, false);
                        cx.notify();
                    } else if this.pane().read(cx).path != path {
                        this.navigate(path, window, cx);
                    }
                } else if this.spring_tree.as_ref() == Some(&path) {
                    this.spring_tree = None;
                    this._spring_task = None;
                }
            });
        }));
    }

    fn clear_spring(&mut self) {
        self.spring_tab = None;
        self.spring_crumb = None;
        self.spring_side = None;
        self.spring_tree = None;
        self._spring_task = None;
    }

    /// Pointer over the hover strip (`part` 0) or the slid-out panel (1):
    /// open after a short dwell, close a little after the pointer leaves both.
    fn peek_hover(&mut self, part: usize, over: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.peek_over[part] = over;
        let want = self.peek_over.iter().any(|o| *o);
        if want == self.sidebar_peek {
            self._peek_task = None;
            return;
        }
        let delay = if want { 150 } else { 220 };
        self._peek_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(delay)).await;
            let _ = this.update(cx, |this, cx| {
                let want = this.peek_over.iter().any(|o| *o);
                if this.sidebar_peek != want {
                    this.sidebar_peek = want;
                    cx.notify();
                }
            });
        }));
    }

    /// Width of the collapsed hover sidebar (design px).
    const STRIP_W: f32 = 48.;

    /// The collapsed hover sidebar: a narrow clip of the compact sidebar, so
    /// its icons sit exactly where the full panel draws them. Hovering it lets
    /// the full panel grow out of it (`render_sidebar_peek`).
    fn render_sidebar_strip(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (bg, border) = (crate::glass::panel(cx), theme.border);
        div()
            .id("sidebar-strip")
            .w(crate::ui::s(Self::STRIP_W))
            .h_full()
            .flex_shrink_0()
            .bg(bg)
            .border_r_1()
            .border_color(border)
            .overflow_hidden()
            .on_hover(cx.listener(|this, over: &bool, window, cx| this.peek_hover(0, *over, window, cx)))
            // Row icons end at ~30 px; labels start at ~38 px. Clip in between.
            .child(div().w(crate::ui::s(31.)).h_full().overflow_hidden().child(self.render_sidebar_as(true, window, cx)))
            .into_any_element()
    }

    /// The full sidebar growing out of the strip over the files: same left
    /// edge, so its icons do not move; only the width animates.
    fn render_sidebar_peek(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let full = crate::ui::s(self.sidebar_w);
        let strip = crate::ui::s(Self::STRIP_W);
        div()
            .id("sidebar-peek")
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(full)
            .overflow_hidden()
            .occlude()
            // It lies over the files, so it is solid on glass too.
            .bg(cx.theme().sidebar)
            .shadow_lg()
            .on_hover(cx.listener(|this, over: &bool, window, cx| this.peek_hover(1, *over, window, cx)))
            .child(self.render_sidebar(window, cx))
            .with_animation(
                "sidebar-peek-grow",
                Animation::new(crate::motion::SLOW).with_easing(crate::motion::ease),
                move |d, t| d.w(strip + (full - strip) * t),
            )
            .into_any_element()
    }

    fn render_tabs(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        prof_scope!("tabs render");
        let _part = crate::perf::part("tabs");
        let theme = cx.theme();
        let (hover_bg, border, fg, muted, primary, toolbar_bg, raised) = (
            theme.list_hover,
            theme.border,
            theme.foreground,
            theme.muted_foreground,
            theme.primary,
            theme.background,
            theme.secondary,
        );
        // "browser": the active tab is a rounded sheet grown out of the toolbar
        // below it; "pills": capsules centred in the title bar.
        let pills = crate::settings::General::get(cx).ui.tab_style == "pills";
        let chrome = chrome_bg(toolbar_bg);
        let sheet = crate::glass::tab(cx);
        let layout = tab_strip_layout(window.viewport_size().width, self.tabs.len(), pills);
        let tab_w = layout.tab;
        let compact_tab = tab_w < crate::ui::s(152.);
        let position = (self.active, self.tabs.len(), layout);
        if self.tab_position.replace(Some(position)) != Some(position) {
            // Browser tabs alternate with a separator. Pills use a flex gap.
            self.tabs_scroll.scroll_to_item(if pills { self.active } else { self.active * 2 });
        }
        // The settings page opens inside the current tab, so it stays marked.
        let active_ix = Some(self.active);
        let ws_handle = cx.entity().downgrade();
        let mut row = h_flex()
            .id("tabs")
            .min_w_0()
            .max_w(layout.row)
            .h_full()
            .when(pills, |d| d.items_center().gap_1())
            .when(!pills, |d| d.items_end())
            .px_1()
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(&self.tabs_scroll)
            .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
                let delta = ev.delta.pixel_delta(crate::ui::s(24.));
                // Vertical wheel over the tab strip scrolls it sideways;
                // horizontal trackpad movement is left to the scroller.
                if f32::from(delta.x) != 0. {
                    return;
                }
                let dy = f32::from(delta.y);
                if dy == 0. {
                    return;
                }
                // A wheel notch advances one tab. Preserve subpixel deltas
                // from touchpads and high-resolution scrolling devices.
                let dy = if ev.delta.precise() {
                    dy
                } else {
                    dy.signum() * f32::from(tab_w + if pills { crate::ui::s(4.) } else { px(1.) })
                };
                let off = this.tabs_scroll.offset();
                let max = f32::from(this.tabs_scroll.max_offset().x).max(0.);
                let next = (f32::from(off.x) + dy).clamp(-max, 0.);
                if next != f32::from(off.x) {
                    this.tabs_scroll.set_offset(point(px(next), off.y));
                    cx.notify();
                }
                cx.stop_propagation();
            }));
        for (ix, tab) in self.tabs.iter().enumerate() {
            let active = Some(ix) == active_ix;
            // A hairline between two inactive browser tabs.
            if !pills && ix > 0 && !active && Some(ix - 1) != active_ix {
                row = row.child(div().self_center().w(px(1.)).h(crate::ui::s(14.)).flex_shrink_0().bg(border));
            } else if !pills && ix > 0 {
                row = row.child(div().w(px(1.)).flex_shrink_0());
            }
            // Two panes: both names, left first, whichever side is active,
            // so the tab keeps its name while Tab moves between them.
            let title = tab.display_title(cx);
            let is_pinned = tab.pinned;
            let is_search_tab = tab.active().read(cx).is_search();
            let tab_path = tab.active().read(cx).path.clone();
            let is_home = fs::is_home(&tab_path);
            let is_analysis = crate::disk_usage::is_page(&tab_path);
            let is_downloads = crate::downloads_ui::is_page(&tab_path);
            let dragged = DraggedTab { ix, title: title.clone().into() };
            let hover_path = tab_path.clone();
            let hover_title = title.clone();
            let (drop_p1, drop_p2, hint_tab_p) = (tab_path.clone(), tab_path.clone(), tab_path);
            let drop_bg = primary.opacity(0.22);
            let drop_side = cx
                .has_active_drag()
                .then_some(self.tab_drop_indicator)
                .flatten()
                .filter(|(i, _)| *i == ix)
                .map(|(_, after)| after);
            row = row.child(
                h_flex()
                    .id(("tab", ix))
                    .group("tab")
                    .relative()
                    // Block window dragging (HTCAPTION) while letting the
                    // parent strip receive wheel events over a tab.
                    .block_mouse_except_scroll()
                    .flex_shrink_0()
                    .when(compact_tab, |d| d.pl_2().pr_1())
                    .when(!compact_tab, |d| d.pl_3().pr_1p5())
                    .w(tab_w)
                    .map(|d| {
                        if pills {
                            d.h(crate::ui::s(28.))
                                .rounded_lg()
                                .border_1()
                                .border_color(if active { border } else { transparent_black() })
                                .bg(if active { raised } else { transparent_black() })
                        } else {
                            d.h(crate::ui::s(32.))
                                .relative()
                                .rounded_t_lg()
                                .bg(if active { sheet.unwrap_or(toolbar_bg) } else { transparent_black() })
                                // Inverted corners: the sheet flows into the toolbar.
                                // (Glass has nothing to cover the strip with.)
                                .when(active && sheet.is_none(), |d| {
                                    let r = crate::ui::s(8.);
                                    let corner = |left: bool| {
                                        div()
                                            .absolute()
                                            .bottom_0()
                                            .size(r)
                                            .when(left, |d| d.left(-r))
                                            .when(!left, |d| d.right(-r))
                                            .bg(toolbar_bg)
                                            .child(
                                                div()
                                                    .size_full()
                                                    .bg(chrome)
                                                    .when(left, |d| d.rounded_br(r))
                                                    .when(!left, |d| d.rounded_bl(r)),
                                            )
                                    };
                                    d.child(corner(true)).child(corner(false))
                                })
                        }
                    })
                    .when(compact_tab, |d| d.gap_1())
                    .when(!compact_tab, |d| d.gap_2())
                    .items_center()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(if active { fg } else { muted })
                    .when(!active, |d| {
                        let prefetch_path = hover_path.clone();
                        let tip_ws = ws_handle.clone();
                        let tip_path = hover_path;
                        let tip_title = hover_title;
                        d.hover(move |s| s.bg(hover_bg.opacity(0.6)).text_color(fg))
                            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                                if *over {
                                    this.prefetch_folder_summary(prefetch_path.clone(), cx);
                                }
                            }))
                            .tooltip(move |window, cx| {
                                let summary = tip_ws
                                    .upgrade()
                                    .and_then(|ws| ws.read(cx).hover_summaries.get(&tip_path).cloned());
                                hover_card_view(tip_path.clone(), tip_title.clone(), summary, window, cx)
                            })
                    })
                    .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(drop_bg).border_color(primary))
                    .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg).border_color(primary))
                    .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                        let inside = ev.bounds.contains(&ev.event.position);
                        let mods = window.modifiers();
                        let paths = ev.drag(cx).paths.clone();
                        pane::update_drag_hint(&paths, &hint_tab_p, inside, mods.shift, mods.control, cx);
                        if !active && inside {
                            this.arm_spring_tab(ix, window, cx);
                        } else if this.spring_tab == Some(ix) {
                            this.clear_spring();
                        }
                    }))
                    .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                        if !active && ev.bounds.contains(&ev.event.position) {
                            this.arm_spring_tab(ix, window, cx);
                        } else if this.spring_tab == Some(ix) {
                            this.clear_spring();
                        }
                    }))
                    .on_drop(cx.listener(move |this, d: &DraggedFiles, window, cx| {
                        cx.stop_propagation();
                        this.clear_spring();
                        pane::clear_drag_hint(cx);
                        pane::drop_files(d.paths.to_vec(), drop_p1.clone(), window, cx);
                    }))
                    .on_drop(cx.listener(move |this, d: &ExternalPaths, window, cx| {
                        cx.stop_propagation();
                        this.clear_spring();
                        pane::drop_files(d.paths().to_vec(), drop_p2.clone(), window, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            window.prevent_default();
                            this.settings_view = None;
                            this.activate(ix, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                            this.close_tab(ix, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                            this.open_tab_menu(ix, ev.position, window, cx)
                        }),
                    )
                    .on_drag(dragged, |d, _, _, cx| cx.new(|_| pane::DragPreview { label: d.title.clone(), show_hint: false }))
                    .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedTab>, _, cx| {
                        let from = ev.drag(cx).ix;
                        if ev.bounds.contains(&ev.event.position) && from != ix {
                            let after = from < ix;
                            if this.tab_drop_indicator != Some((ix, after)) {
                                this.tab_drop_indicator = Some((ix, after));
                                cx.notify();
                            }
                        } else if this.tab_drop_indicator.is_some_and(|(i, _)| i == ix) {
                            this.tab_drop_indicator = None;
                            cx.notify();
                        }
                    }))
                    .on_drop(cx.listener(move |this, d: &DraggedTab, _, cx| this.reorder_tab(d.ix, ix, cx)))
                    .when_some(drop_side, |d, after| {
                        d.child(
                            div()
                                .absolute()
                                .top(crate::ui::s(4.))
                                .bottom(crate::ui::s(4.))
                                .w(px(2.))
                                .rounded_full()
                                .bg(primary)
                                .when(!after, |d| d.left_0())
                                .when(after, |d| d.right_0()),
                        )
                    })
                    .child(if is_search_tab {
                        Icon::new(Lucide::Search).size_3p5().text_color(if active { primary } else { muted })
                    } else if is_downloads {
                        Icon::new(Lucide::Download).size_3p5().text_color(if active { primary } else { muted })
                    } else if is_analysis {
                        Icon::new(Lucide::ChartPie).size_3p5().text_color(if active { primary } else { muted })
                    } else if is_home {
                        Icon::new(Lucide::House).size_3p5().text_color(if active { primary } else { muted })
                    } else {
                        Icon::new(IconName::Folder).size_3p5().text_color(if active { primary } else { muted })
                    })
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .when_some(self.hop_hint_for(&HopTarget::Tab(ix)), |d, code| {
                        d.child(hop_badge(&code, cx))
                    })
                    .when(is_pinned, |d| {
                        d.child(Icon::new(Lucide::Pin).size_3().text_color(if active { primary } else { muted }))
                    })
                    .when(!is_pinned, |d| {
                        d.child(
                            h_flex()
                                .id(("close-tab", ix))
                                .role(Role::Button)
                                .aria_label(tr("Закрыть вкладку"))
                                .when(!active, |d| d.opacity(0.).group_hover("tab", |s| s.opacity(1.)))
                                .size(crate::ui::s(18.))
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .rounded_sm()
                                .cursor_pointer()
                                .text_color(muted)
                                .hover(move |s| s.bg(hover_bg).text_color(fg))
                                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(tr("Закрыть вкладку")).build(window, cx))
                                .child(Icon::new(IconName::Close).size_3())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        window.prevent_default();
                                        this.close_tab(ix, window, cx);
                                    }),
                                ),
                        )
                    })
                    .with_animation(
                        ("tab-in", tab.layout.first().entity_id()),
                        Animation::new(crate::motion::SLOW).with_easing(crate::motion::ease),
                        move |d, t| {
                            if t >= 1. {
                                return d;
                            }
                            // A tab revealed on the first frame must already
                            // occupy its full width in a scrolling strip.
                            d.when(!layout.overflow, |d| d.w(tab_w * t)).opacity(t)
                        },
                    ),
            );
        }
        let add = h_flex()
            .id("new-tab")
            .role(Role::Button)
            .aria_label(tr("Новая вкладка"))
            .occlude()
            .size(crate::ui::s(24.))
            .flex_shrink_0()
            // Browser tabs (32 px scaled) sit on the bottom edge: centre the
            // button on them, not on the bottom of the row.
            .when(!pills, |d| d.mb(crate::ui::s(4.)))
            .when(pills, |d| d.self_center())
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .text_color(muted)
            .hover(move |s| s.bg(hover_bg).text_color(fg))
            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(tr("Новая вкладка")).build(window, cx))
            .child(Icon::new(IconName::Plus).size_3p5())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.settings_view = None;
                    this.on_new_tab(&NewTab, window, cx);
                }),
            );
        h_flex()
            .h_full()
            .min_w_0()
            .items_end()
            .child(row)
            .child(add)
            .when(layout.overflow, |d| {
                d.child(
                    div()
                        .occlude()
                        .flex_shrink_0()
                        .when(!pills, |d| d.mb(crate::ui::s(4.)))
                        .when(pills, |d| d.self_center())
                        .child(
                            Button::new("tab-overflow")
                                .ghost()
                                .small()
                                .icon(IconName::ChevronDown)
                                .named_tooltip(tr("Поиск по вкладкам"))
                                .on_click(cx.listener(|this, _, w, cx| this.open_tab_search(w, cx))),
                        ),
                )
            })
    }

    fn render_toolbar(&self, viewport_w: f32, cx: &mut Context<Self>) -> impl IntoElement {
        prof_scope!("toolbar render");
        let _part = crate::perf::part("toolbar");
        let pane_ref = self.pane().read(cx);
        let (back, forward, up) = (pane_ref.can_go_back(), pane_ref.can_go_forward(), pane_ref.can_go_up());
        let ui = crate::settings::General::get(cx).ui;
        let (commands, ops_button) = (ui.command_bar, ui.ops_button);
        let filter = pane_ref.filter.clone();
        let filter_visible = pane_ref.filter_open || !filter.read(cx).value().is_empty() || crate::settings::General::get(cx).fields_open;
        let current_path = pane_ref.path.clone();
        let search_title = pane_ref.is_search().then(|| pane_ref.title());
        let dual = self.tabs[self.active].layout.is_split();
        let previewing = self.preview.is_some();
        let fields_open = crate::settings::General::get(cx).fields_open;
        let search_visible = fields_open
            || self.search_open
            || !self.search.read(cx).value().is_empty();
        let pane = self.pane().clone();
        let theme = cx.theme();
        let (bar_bg, border, muted, fg, accent) = (
            crate::glass::canvas(cx),
            theme.border,
            theme.muted_foreground,
            theme.foreground,
            theme.accent,
        );
        type PaneFn = fn(&mut FilePane, &mut Window, &mut Context<FilePane>);
        let ws_nav = cx.entity().downgrade();
        let nav = move |id: &'static str, icon: IconName, tip: &'static str, enabled: bool, f: PaneFn, history: Option<bool>| {
            let pane = pane.clone();
            let ws = ws_nav.clone();
            let button = Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .named_tooltip(tip)
                .disabled(!enabled)
                .on_click(move |_, window, cx| pane.update(cx, |pane, cx| f(pane, window, cx)));
            if let Some(forward) = history {
                button.on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                    cx.stop_propagation();
                    window.prevent_default();
                    let _ = ws.update(cx, |ws, cx| ws.open_history_menu(forward, ev.position, window, cx));
                })
            } else {
                button
            }
        };
        let ws_handle = cx.entity().downgrade();
        let address_for_paste = self.address.clone();
        h_flex()
            .h(crate::ui::s(36.))
            .gap_1()
            .px_2()
            .bg(bar_bg)
            .border_b_1()
            .border_color(border)
            .items_center()
            .child(nav("back", IconName::ArrowLeft, tr("Назад"), back, FilePane::go_back, Some(false)))
            .child(nav("forward", IconName::ArrowRight, tr("Вперёд"), forward, FilePane::go_forward, Some(true)))
            .child(nav("up", IconName::ArrowUp, tr("Вверх"), up, FilePane::go_up, None))
            .child(nav("refresh", IconName::RefreshCw, tr("Обновить"), true, |pane, _, cx| pane.refresh(cx), None))
            .child(div().w(px(1.)).h(crate::ui::s(16.)).mx_0p5().bg(border))
            .child({
                let path = current_path;
                div()
                    .flex_1()
                    .min_w_0()
                    .relative()
                    .when(self.address_editing, |d| {
                        d.key_context("AddressBar")
                            .on_action(cx.listener(Self::on_address_complete))
                            .on_action(cx.listener(Self::on_address_complete_prev))
                            .capture_key_down(cx.listener(Self::on_address_key))
                            .child({
                                let ws = ws_handle.clone();
                                let address = address_for_paste.clone();
                                Input::new(&self.address).small().on_paste(move |item, window, cx| {
                                    let Some(text) = item.text() else { return false };
                                    if !is_full_path_paste(&text) {
                                        return false;
                                    }
                                    let Some(path) = parse_clipboard_path(&text) else { return false };
                                    let cleaned = path.to_string_lossy().into_owned();
                                    address.update(cx, |input, cx| input.set_value(cleaned.clone(), window, cx));
                                    let ws = ws.clone();
                                    window.defer(cx, move |_window, cx| {
                                        let _ = ws.update(cx, |ws, cx| {
                                            ws.update_suggestions(cleaned, cx);
                                            cx.notify();
                                        });
                                    });
                                    // Swallow the paste: the whole field was replaced.
                                    true
                                })
                            })
                            .when(!self.suggest.is_empty(), |d| d.child(self.render_suggestions(cx)))
                    })
                    .when(!self.address_editing, |d| {
                        let max_crumbs = if viewport_w < 780. {
                            3
                        } else if viewport_w < 1050. {
                            4
                        } else {
                            6
                        };
                        let crumbs = compact_crumbs(&breadcrumbs(&path), max_crumbs);
                        let last_ix = crumbs.len().saturating_sub(1);
                        // No "/" after a root crumb that already ends with a separator or
                        // directly before a "/" root crumb ("Disk analysis / / home").
                        let sep_after: Vec<bool> = crumbs
                            .iter()
                            .enumerate()
                            .map(|(i, (l, _))| {
                                !l.ends_with(['/', '\\']) && crumbs.get(i + 1).is_none_or(|(next, _)| next != "/")
                            })
                            .collect();
                        let is_search = search_title.is_some();
                        d.child(
                            h_flex()
                                .id("address-breadcrumbs")
                                .w_full()
                                .h(crate::ui::s(28.))
                                .px_1p5()
                                .rounded_md()
                                .hover(move |s| s.bg(accent.opacity(0.35)))
                                .gap_0p5()
                                .items_center()
                                .overflow_x_scroll()
                                .restrict_scroll_to_axis()
                                .track_scroll(&self.crumbs_scroll)
                                .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                                    let delta = ev.delta.pixel_delta(crate::ui::s(24.));
                                    // Vertical wheel over the address bar scrolls the
                                    // crumbs sideways; horizontal input is left to GPUI.
                                    if f32::from(delta.x) != 0. {
                                        return;
                                    }
                                    let dy = f32::from(delta.y);
                                    if dy == 0. {
                                        return;
                                    }
                                    let off = this.crumbs_scroll.offset();
                                    let max = f32::from(this.crumbs_scroll.max_offset().x).max(0.);
                                    let next = (f32::from(off.x) + dy).clamp(-max, 0.);
                                    if next != f32::from(off.x) {
                                        this.crumbs_scroll.set_offset(point(px(next), off.y));
                                        cx.notify();
                                    }
                                    cx.stop_propagation();
                                }))
                                .when_some(search_title.clone(), |bar, q_title| {
                                    let p_clear = self.pane().clone();
                                    bar.child(Icon::new(Lucide::Search).size_3p5().text_color(cx.theme().primary))
                                        .child(
                                            div()
                                                .px_1p5()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(fg)
                                                .truncate()
                                                .child(q_title),
                                        )
                                        .child(
                                            Button::new("crumb-clear-search")
                                                .ghost()
                                                .xsmall()
                                                .icon(IconName::Close)
                                                .named_tooltip(tr("Выйти из поиска"))
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    this.search.update(cx, |s, cx| s.set_value("", window, cx));
                                                    p_clear.update(cx, |p, cx| p.search(String::new(), window, cx));
                                                })),
                                        )
                                })
                                .when(!is_search, |bar| {
                                    bar.children(crumbs.into_iter().enumerate().map(|(i, (label, seg_path))| {
                                    let (drop_c1, drop_c2, spr_c1, spr_c2) = (
                                        seg_path.clone(),
                                        seg_path.clone(),
                                        seg_path.clone(),
                                        seg_path.clone(),
                                    );
                                    let drop_bg = accent;
                                    let is_last = i == last_ix;
                                    let tip_ws = ws_handle.clone();
                                    let tip_path = seg_path.clone();
                                    let tip_title = label.clone();
                                    h_flex()
                                        .gap_0p5()
                                        .items_center()
                                        .min_w_0()
                                        .when(is_last, |c| c.flex_shrink_0().max_w(crate::ui::s(240.)))
                                        .when(!is_last, |c| c.flex_shrink(1.).max_w(crate::ui::s(160.)))
                                        .when(i > 0 && sep_after[i - 1], |c| {
                                            c.child(div().px_0p5().flex_shrink_0().text_xs().text_color(muted.opacity(0.6)).child("/"))
                                        })
                                        .child(
                                            div()
                                                .id(("crumb", i))
                                                .min_w_0()
                                                .truncate()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_md()
                                                .text_xs()
                                                .font_weight(if is_last {
                                                    FontWeight::MEDIUM
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(if is_last { fg } else { muted })
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(accent).text_color(fg))
                                                .when(!is_last, |c| {
                                                    let prefetch_path = tip_path.clone();
                                                    c.on_hover(cx.listener(move |this, over: &bool, _, cx| {
                                                        if *over {
                                                            this.prefetch_folder_summary(prefetch_path.clone(), cx);
                                                        }
                                                    }))
                                                    .tooltip(move |window, cx| {
                                                        let summary = tip_ws.upgrade().and_then(|ws| {
                                                            ws.read(cx).hover_summaries.get(&tip_path).cloned()
                                                        });
                                                        hover_card_view(
                                                            tip_path.clone(),
                                                            tip_title.clone(),
                                                            summary,
                                                            window,
                                                            cx,
                                                        )
                                                    })
                                                })
                                                .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(drop_bg))
                                                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                                                .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                                                    let inside = ev.bounds.contains(&ev.event.position);
                                                    let mods = window.modifiers();
                                                    let paths = ev.drag(cx).paths.clone();
                                                    pane::update_drag_hint(&paths, &spr_c1, inside, mods.shift, mods.control, cx);
                                                    if i != last_ix && inside {
                                                        this.arm_spring_crumb(spr_c1.clone(), window, cx);
                                                    } else if this.spring_crumb.as_ref() == Some(&spr_c1) {
                                                        this.clear_spring();
                                                    }
                                                }))
                                                .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                                                    if i != last_ix && ev.bounds.contains(&ev.event.position) {
                                                        this.arm_spring_crumb(spr_c2.clone(), window, cx);
                                                    } else if this.spring_crumb.as_ref() == Some(&spr_c2) {
                                                        this.clear_spring();
                                                    }
                                                }))
                                                .on_drop(cx.listener(move |this, d: &DraggedFiles, window, cx| {
                                                    cx.stop_propagation();
                                                    this.clear_spring();
                                                    pane::clear_drag_hint(cx);
                                                    pane::drop_files(d.paths.to_vec(), drop_c1.clone(), window, cx);
                                                }))
                                                .on_drop(cx.listener(move |this, d: &ExternalPaths, window, cx| {
                                                    cx.stop_propagation();
                                                    this.clear_spring();
                                                    pane::drop_files(d.paths().to_vec(), drop_c2.clone(), window, cx);
                                                }))
                                                .child(
                                                    h_flex()
                                                        .gap_1()
                                                        .items_center()
                                                        .min_w_0()
                                                        .child(div().min_w_0().truncate().child(label))
                                                        .when_some(
                                                            self.hop_hint_for(&HopTarget::Crumb(seg_path.clone())),
                                                            |d, code| d.child(hop_badge(&code, cx)),
                                                        ),
                                                )
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, window, cx| {
                                                        cx.stop_propagation();
                                                        this.navigate(seg_path.clone(), window, cx);
                                                    }),
                                                ),
                                        )
                                    }))
                                })
                                .child(
                                    div()
                                        .id("crumb-edit-trigger")
                                        .flex_1()
                                        .min_w(crate::ui::s(28.))
                                        .h_full()
                                        .cursor_text()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.on_focus_address(&FocusAddress, window, cx);
                                            }),
                                        ),
                                ),
                        )
                    })
            })
            .when(!commands, |bar| bar.child(
                Button::new("tb-palette")
                    .ghost()
                    .small()
                    .icon(Lucide::Command)
                    .named_tooltip(trf("Палитра команд  {}", &[&keymap::shortcut("OpenPalette", cx)]))
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.dispatch_action(Box::new(OpenPalette), cx);
                    })),
            ))
            .child(
                Button::new("tb-filter-btn")
                    .ghost()
                    .small()
                    .icon(Lucide::ListFilter)
                    .selected(filter_visible || self.pane().read(cx).filter_spec().is_active())
                    .named_tooltip(trf("Фильтр  {}", &[&keymap::shortcut("FocusFilter", cx)]))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let pane = this.pane().clone();
                        let (open, empty) = {
                            let p = pane.read(cx);
                            (p.filter_open, p.filter.read(cx).value().is_empty())
                        };
                        if open && empty {
                            pane.update(cx, |p, cx| {
                                p.filter_open = false;
                                cx.notify();
                            });
                            this.leave_input(window, cx);
                            cx.notify();
                        } else {
                            this.on_focus_filter(&FocusFilter, window, cx);
                        }
                    })),
            )
            .when(filter_visible, |d| {
                d.child(
                    div()
                        .id("tb-filter-field")
                        .w(crate::ui::s(150.))
                        .min_w(crate::ui::s(70.))
                        .flex_shrink(1.)
                        .overflow_hidden()
                        // Room for the focus ring, which is drawn around the field.
                        .p(px(3.))
                        .m(px(-3.))
                        .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            if ev.keystroke.key == "escape" && !ev.keystroke.modifiers.modified() {
                                // First Escape resets the active filter immediately and focuses the list.
                                cx.stop_propagation();
                                let pane = this.pane().clone();
                                pane.update(cx, |p, cx| p.reset_filter(window, cx));
                                this.leave_input(window, cx);
                            }
                        }))
                        .child(Input::new(&filter).small().cleanable(true))
                        .with_animation(
                            "tb-filter-in",
                            Animation::new(crate::motion::FAST).with_easing(crate::motion::ease),
                            |d, t| d.opacity(t),
                        ),
                )
            })
            .child(
                Button::new("tb-search-btn")
                    .ghost()
                    .small()
                    .icon(Lucide::Search)
                    .selected(search_visible)
                    .named_tooltip(search_hint(cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.search_open && this.search.read(cx).value().is_empty() {
                            this.search_open = false;
                            this.leave_input(window, cx);
                            cx.notify();
                        } else {
                            this.on_focus_search(&FocusSearch, window, cx)
                        }
                    })),
            )
            .when(search_visible, |d| {
                d.child(
                    div()
                        .id("tb-search-field")
                        .w(crate::ui::s(190.))
                        .min_w(crate::ui::s(80.))
                        .flex_shrink(1.)
                        .overflow_hidden()
                        // Room for the focus ring, which is drawn around the field.
                        .p(px(3.))
                        .m(px(-3.))
                        .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            let ks = &ev.keystroke;
                            if ks.key == "escape" && !ks.modifiers.modified() {
                                cx.stop_propagation();
                                this.search_open = false;
                                this.leave_input(window, cx);
                                return;
                            }
                            if !ks.modifiers.modified() && (ks.key == "up" || ks.key == "down") {
                                cx.stop_propagation();
                                let current = this.search.read(cx).value().to_string();
                                let next = if ks.key == "up" {
                                    this.search_history.prev(&current)
                                } else {
                                    this.search_history.next()
                                };
                                if let Some(text) = next {
                                    this.search.update(cx, |input, cx| input.set_value(text, window, cx));
                                }
                                cx.notify();
                            }
                        }))
                        .child(Input::new(&self.search).small().cleanable(true))
                        .with_animation(
                            "tb-search-in",
                            Animation::new(crate::motion::FAST).with_easing(crate::motion::ease),
                            |d, t| d.opacity(t),
                        ),
                )
            })
            .when(crate::plugins::search_plugin_id().is_some(), |d| {
                d.child(
                    Button::new("tb-semantic-btn")
                        .ghost()
                        .small()
                        .icon(Lucide::ScanEye)
                        .named_tooltip(trf("Умный поиск  {}", &[&keymap::shortcut("OpenSemanticSearch", cx)]))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_open_semantic_search(&OpenSemanticSearch, window, cx);
                        })),
                )
            })
            .map(|bar| {
                if commands {
                    return bar;
                }
                bar.child(div().w(px(1.)).h(crate::ui::s(18.)).mx_0p5().bg(border))
            .child(
                Button::new("dual")
                    .ghost()
                    .small()
                    .icon(Lucide::Columns2)
                    .selected(dual)
                    .named_tooltip(trf("Две панели  {}", &[&keymap::shortcut("ToggleDual", cx)]))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.on_toggle_dual(&ToggleDual, window, cx)
                    })),
            )
            .when(dual, |bar| {
                bar.child(
                    Button::new("compare-panes")
                        .ghost()
                        .small()
                        .icon(Lucide::ArrowLeftRight)
                        .named_tooltip(trf("Сравнить панели  {}", &[&keymap::shortcut("ComparePanes", cx)]))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_compare(&ComparePanes, window, cx)
                        })),
                )
                .child(
                    Button::new("per-pane-tabs")
                        .ghost()
                        .small()
                        .icon(IconName::GalleryVerticalEnd)
                        .selected(self.per_pane)
                        .named_tooltip(if self.per_pane {
                            tr("Вкладки у каждой панели — сделать общими")
                        } else {
                            tr("Общие вкладки — сделать у каждой панели свои")
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            let on = !this.per_pane;
                            this.set_per_pane(on, window, cx);
                        })),
                )
            })
            .child(
                Button::new("preview")
                    .ghost()
                    .small()
                    .icon(Lucide::Eye)
                    .selected(previewing)
                    .named_tooltip(trf("Предпросмотр  {}", &[&keymap::shortcut("TogglePreview", cx)]))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.on_toggle_preview(&TogglePreview, window, cx)
                    })),
            )
            .when(previewing, |bar| {
                bar.child(
                    Button::new("preview-place")
                        .ghost()
                        .small()
                        .icon(if self.preview_bottom { IconName::PanelBottom } else { IconName::PanelRight })
                        .named_tooltip(if self.preview_bottom {
                            tr("Предпросмотр снизу — переставить вправо")
                        } else {
                            tr("Предпросмотр справа — переставить вниз")
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.preview_bottom = !this.preview_bottom;
                            this.schedule_save(cx);
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new("filters")
                    .ghost()
                    .small()
                    .icon(Lucide::SlidersHorizontal)
                    .selected(self.show_filters || self.pane().read(cx).filter_spec().is_active())
                    .named_tooltip(trf("Фильтры и группы  {}  (в поле фильтра: *.jpg; *.png или /regex/)", &[&keymap::shortcut("ToggleFilters", cx)]))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_filters = !this.show_filters;
                        cx.notify();
                    })),
            )
            })
            .when(crate::downloads_ui::offered(cx), |bar| {
                bar.child(
                    Button::new("tb-downloads")
                        .ghost()
                        .small()
                        .icon(Lucide::Download)
                        .selected(crate::downloads_ui::is_page(&self.pane().read(cx).path))
                        .named_tooltip(trf("Загрузки  {}", &[&keymap::shortcut("OpenDownloads", cx)]))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_open_downloads(&OpenDownloads, window, cx);
                        })),
                )
            })
            .when(ops_button, |bar| bar.child(self.render_ops_button(cx)))
    }

    /// Completions under the address bar.
    fn render_suggestions(&self, cx: &mut Context<Self>) -> impl IntoElement {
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

    /// Copy/move jobs with progress, pause and cancel, above the status bar.
    /// Opens a conflict dialog if any running file operation is waiting for a
    /// user decision. Called from `watch_jobs` (never inside `render`).
    fn check_pending_conflict(&self, window: &mut Window, cx: &mut Context<Self>) {
        let jobs: Vec<std::sync::Arc<ops::Job>> = ops::JOBS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if jobs.is_empty() {
            return;
        }
        // Ask about the first pending conflict (globally guarded across windows).
        // A window that showed it and is gone gives the question back.
        {
            let mut owner = ASKING_CONFLICT.lock().unwrap_or_else(|e| e.into_inner());
            if owner.is_some_and(|w| !cx.windows().iter().any(|h| h.window_id() == w)) {
                *owner = None;
            }
        }
        let pending = jobs.iter().find(|j| j.asking.lock().unwrap_or_else(|e| e.into_inner()).is_some());
        let mine = window.window_handle().window_id();
        let claimed = pending.is_some() && {
            let mut owner = ASKING_CONFLICT.lock().unwrap_or_else(|e| e.into_inner());
            owner.is_none() && owner.replace(mine).is_none()
        };
        if let Some(job) = pending.filter(|_| claimed) {
            let name = job.asking.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
            // Read by the job's thread before it asked.
            let rows = job.asking_versions.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let job = job.clone();
            let for_all = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            // Answered once, by whatever comes first: a button, Esc, the
            // dialog closing. No answer = the operation is cancelled.
            let settled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let settle = {
                let (job, settled) = (job.clone(), settled.clone());
                std::rc::Rc::new(move |answer: Option<(ops::Conflict, bool)>| {
                    if settled.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    match answer {
                        Some((c, all)) => job.answer(c, all),
                        None => job.request_cancel(),
                    }
                    *ASKING_CONFLICT.lock().unwrap_or_else(|e| e.into_inner()) = None;
                })
            };
            window.open_centered(cx, move |dialog, _, cx| {
                let muted = cx.theme().muted_foreground;
                let all_on = for_all.load(std::sync::atomic::Ordering::Relaxed);
                let choice = |id: &'static str, label: &'static str, c: ops::Conflict| {
                    let (settle, for_all) = (settle.clone(), for_all.clone());
                    Button::new(id).small().label(label).on_click(move |_, window, cx| {
                        settle(Some((c, for_all.load(std::sync::atomic::Ordering::Relaxed))));
                        window.close_dialog(cx);
                    })
                };
                let warn = cx.theme().warning;
                // Two rows, "from" and "into" a folder, to the second; the
                // newer one is marked only when it is newer by a second or more.
                let version = |label: String, info: Option<(u64, Option<std::time::SystemTime>)>, newer: bool| {
                    let (size, when) = info.map_or((String::new(), tr("нет сведений").to_string()), |(s, t)| {
                        (fs::format_size(s), fs::format_time_secs(t))
                    });
                    h_flex()
                        .gap_3()
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        .child(div().w(crate::ui::s(80.)).flex_shrink_0().text_right().child(size))
                        .child(
                            div()
                                .w(crate::ui::s(210.))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .child(if newer { trf("{} · новее", &[&when]) } else { when }),
                        )
                };
                let table = rows.clone().map(|v| {
                    let (ta, tb) = (v.new.and_then(|x| x.1), v.old.and_then(|x| x.1));
                    let order = fs::newer_of(ta, tb);
                    let a_newer = order == Some(Some(std::cmp::Ordering::Greater));
                    let b_newer = order == Some(Some(std::cmp::Ordering::Less));
                    let place = |p: &std::path::Path| p.parent().map(fs::display_name).unwrap_or_default();
                    v_flex()
                        .gap_1()
                        .text_sm()
                        .child(version(trf("Из папки «{}»", &[&place(&v.from)]), v.new, a_newer))
                        .child(version(trf("В папке «{}»", &[&place(&v.to)]), v.old, b_newer))
                        .when(order == Some(None), |d| {
                            d.child(div().text_xs().text_color(muted).child(tr("Время изменения отличается меньше чем на секунду")))
                        })
                        .when(b_newer, |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(warn)
                                    .child(tr("Файл в папке назначения новее: «Заменить» удалит более свежую версию")),
                            )
                        })
                        .child(div().text_xs().text_color(muted).child(trf(
                            "«Оставить оба» назовёт копию «{}»",
                            &[&fs::display_name(&v.both)],
                        )))
                });
                let cancel = {
                    let settle = settle.clone();
                    Button::new("c-cancel").small().ghost().label(tr("Отменить операцию")).on_click(move |_, window, cx| {
                        settle(None);
                        window.close_dialog(cx);
                    })
                };
                let toggle = {
                    let for_all = for_all.clone();
                    h_flex()
                        .id("c-all")
                        .gap_2()
                        .items_center()
                        .cursor_pointer()
                        .child(
                            gpui_kit::component::checkbox::Checkbox::new("c-all-box")
                                .checked(all_on)
                                // The caption beside it is drawn apart: name it.
                                .accessibility_label(tr("Применить к остальным конфликтам")),
                        )
                        .child(div().text_sm().child(tr("Применить к остальным конфликтам")))
                        .on_click(move |_, window, _| {
                            for_all.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                            window.refresh();
                        })
                };
                let (on_esc, on_closed) = (settle.clone(), settle.clone());
                dialog
                    .title(trf("«{}» уже есть", &[&name]))
                    .w(crate::ui::s(560.))
                    .close_button(false)
                    .overlay_closable(false)
                    // Enter decides nothing: only a chosen button does.
                    .on_ok(|_, _, _| false)
                    // Esc = "Cancel the operation".
                    .on_cancel(move |_, _, _| {
                        on_esc(None);
                        true
                    })
                    .on_close(move |_, _, _| on_closed(None))
                    .child(
                        v_flex()
                            .gap_3()
                            .children(table)
                            .when(rows.is_none(), |d| {
                                d.child(div().text_color(muted).child(trf("«{}» уже есть в папке назначения.", &[&name])))
                            })
                            .child(toggle),
                    )
                    .footer(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(cancel)
                            .child(div().flex_1())
                            .child(choice("c-skip", tr("Пропустить"), ops::Conflict::Skip))
                            .child(choice("c-rename", tr("Оставить оба"), ops::Conflict::Rename))
                            .child(choice("c-replace", tr("Заменить"), ops::Conflict::Replace)),
                    )
            });
        }
    }

    fn render_jobs(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        // The operations center shows them instead.
        if crate::settings::General::get(cx).ui.ops_button {
            return None;
        }
        let jobs: Vec<std::sync::Arc<ops::Job>> = ops::JOBS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if jobs.is_empty() {
            return None;
        }
        let border = cx.theme().border;
        let mut panel = v_flex().gap_1().px_3().py_1().border_t_1().border_color(border);
        for job in jobs {
            panel = panel.child(commands::job_row(&job, false, cx));
        }
        Some(panel.into_any_element())
    }

    /// Redraws the jobs panel while jobs run; drops finished ones after a while.
    fn watch_jobs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._jobs_task = Some(cx.spawn_in(window, async move |this, cx| {
            let mut seen = u64::MAX;
            ops::touched_since(&mut seen);
            let mut jobs_before = (false, 0, 0u64);
            let mut cloud_rev = crate::cloud_vfs::dirty_revision();
            let mut cloud_accounts: HashMap<String, u64> = HashMap::new();
            let mut sizes = (crate::folder_sizes::revision(), std::time::Instant::now());
            #[cfg(windows)]
            let mut on_taskbar = None;
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                #[cfg(windows)]
                if this.update_in(cx, |_, window, cx| commands::downloads_on_taskbar(&mut on_taskbar, window, cx)).is_err() {
                    break;
                }
                let Ok(center) = this.read_with(cx, |_, cx| crate::settings::General::get(cx).ui.ops_button) else { break };
                let jobs = commands::tidy_jobs(center);
                // Redraw while an operation is running or whenever the job list/state changed.
                let busy = jobs.0 || jobs != jobs_before;
                jobs_before = jobs;
                // Something on a cloud changed (a transfer ended, a delete...):
                // clouds have no folder watcher, so reload their panes.
                if this.update_in(cx, |ws, window, cx| ws.check_pending_conflict(window, cx)).is_err() {
                    break;
                }
                // An unknown SFTP server asks whether to trust its key.
                if let Some(req) = crate::cloud_vfs::take_hostkey_request()
                    && this.update_in(cx, |_, window, cx| crate::cloud_ui::ask_host_key(req, window, cx)).is_err()
                {
                    break;
                }
                let cur_cloud = crate::cloud_vfs::dirty_revision();
                if cur_cloud != cloud_rev {
                    cloud_rev = cur_cloud;
                    if this.update(cx, |ws, cx| ws.reload_cloud_panes(&mut cloud_accounts, cx)).is_err() {
                        break;
                    }
                }
                let done = ops::touched_since(&mut seen);
                if !done.is_empty() && this.update(cx, |ws, cx| ws.reload_touched_panes(&done, cx)).is_err() {
                    break;
                }
                if sizes.0 != crate::folder_sizes::revision() && sizes.1.elapsed() >= crate::folder_sizes::LOOK_EVERY {
                    sizes = (crate::folder_sizes::revision(), std::time::Instant::now());
                    let shown = this.update(cx, |ws, cx| {
                        for p in ws.all_panes() {
                            p.update(cx, |pane, cx| pane.look_at_sizes(cx));
                        }
                    });
                    if shown.is_err() {
                        break;
                    }
                }
                if busy && this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
    }

    /// A pane, or the start page when the pane is on it.
    fn pane_view(&self, pane: &Entity<FilePane>, cx: &mut Context<Self>) -> AnyElement {
        let (home, disk, downloads, parents) = {
            let p = pane.read(cx);
            let home = fs::is_home(&p.path) && !p.is_search();
            let disk = p.disk_view().cloned();
            let downloads = p.downloads_view().cloned();
            let parents = p.parent_columns();
            (home, disk, downloads, parents)
        };
        let base: AnyElement = if home {
            self.render_home(pane, cx).into_any_element()
        } else if let Some(view) = disk {
            cached_view(view)
        } else if let Some(view) = downloads {
            cached_view(view)
        } else {
            // Cached: a frame caused by another view (hovering rows of the other
            // pane, the preview, the sidebar) reuses this pane's last layout and
            // paint instead of building it again.
            let list = if no_view_cache() {
                pane.clone().into_any_element()
            } else {
                pane.clone().cached(StyleRefinement::default().size_full()).into_any_element()
            };
            match parents {
                Some(parents) => h_flex()
                    .size_full()
                    .child(parents)
                    .child(div().flex_1().min_w_0().h_full().child(list))
                    .into_any_element(),
                None => list,
            }
        };
        if self.pane() == pane {
            if let Some(overlay) = self.hop_rows_overlay(cx) {
                return div().relative().size_full().child(base).child(overlay).into_any_element();
            }
        }
        base
    }

    fn render_split_node(
        &self,
        node: &folderfox_core::split_tree::SplitNode,
        split: &SplitLayout<Entity<FilePane>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use folderfox_core::split_tree::{SplitAxis, SplitNode};
        match node {
            SplitNode::Pane { id } => {
                let id = *id;
                let Some(pane) = split.get(id) else {
                    return div().flex_1().into_any_element();
                };
                let active = split.active_id() == id;
                pane.update(cx, |p, cx| p.set_side_active(active, cx));
                let title = pane.read(cx).title();
                let theme = cx.theme();
                let (border, primary, muted, fg, bar_bg) = (
                    theme.border,
                    theme.primary,
                    theme.muted_foreground,
                    theme.foreground,
                    crate::glass::title(theme.title_bar, cx),
                );
                let view = self.pane_view(pane, cx);
                let pane_id = pane.entity_id();
                v_flex()
                    .id(("split-leaf", id as usize))
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .size_full()
                    .overflow_hidden()
                    .border_1()
                    .border_color(if active { primary.opacity(0.65) } else { border.opacity(0.5) })
                    // On the way down: rows and other parts of the pane stop
                    // the press from bubbling up to the handler below.
                    .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                        this.mark_active(pane_id, window, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.activate_split_pane(id, window, cx);
                        }),
                    )
                    .child(
                        h_flex()
                            .h(crate::ui::s(24.))
                            .px_2()
                            .gap_2()
                            .items_center()
                            .bg(bar_bg)
                            .border_b_1()
                            .border_color(border)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(if active { fg } else { muted })
                                    .child(title),
                            )
                            .child(self.render_pane_close(id, cx)),
                    )
                    .child(div().flex_1().min_w_0().min_h_0().overflow_hidden().bg(crate::glass::files(cx)).child(view))
                    .into_any_element()
            }
            SplitNode::Split { axis, ratio, first, second } => {
                let first_el = self.render_split_node(first, split, cx);
                let second_el = self.render_split_node(second, split, cx);
                let border = cx.theme().border;
                match axis {
                    SplitAxis::Horizontal => h_flex()
                        .size_full()
                        .min_w_0()
                        .min_h_0()
                        .child(div().h_full().min_w_0().flex_shrink_0().w(relative(*ratio)).child(first_el))
                        .child(div().w(px(2.)).h_full().bg(border))
                        .child(div().h_full().flex_1().min_w_0().overflow_hidden().child(second_el))
                        .into_any_element(),
                    SplitAxis::Vertical => v_flex()
                        .size_full()
                        .min_w_0()
                        .min_h_0()
                        .child(div().w_full().min_h_0().flex_shrink_0().h(relative(*ratio)).child(first_el))
                        .child(div().h(px(2.)).w_full().bg(border))
                        .child(div().w_full().flex_1().min_h_0().overflow_hidden().child(second_el))
                        .into_any_element(),
                }
            }
        }
    }

    /// The cross in the header of a pane of a split tab.
    fn render_pane_close(&self, id: PaneId, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (fg, muted) = (cx.theme().foreground, cx.theme().muted_foreground);
        div()
            .id(("split-close", id as usize))
            .role(Role::Button)
            .aria_label(tr("Закрыть панель"))
            .cursor_pointer()
            .p(px(2.))
            .rounded_sm()
            .text_color(muted)
            .hover(move |s| s.text_color(fg))
            .tooltip(|window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tr("Закрыть панель")).build(window, cx)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.close_split_pane(id, window, cx);
                }),
            )
            .child(Icon::new(Lucide::X).size(crate::ui::s(12.)))
    }

    fn wrap_tab_split_drop_zones(&self, content: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        if self.per_pane || !cx.has_active_drag() {
            return content;
        }
        use folderfox_core::split_tree::SplitAxis;
        let primary = cx.theme().primary;
        let zone = |id: &'static str, axis: SplitAxis, first_side: bool, pos: fn(Div) -> Div, cx: &mut Context<Self>| {
            pos(div().absolute())
                .id(id)
                .drag_over::<DraggedTab>(move |s, _, _, _| {
                    s.bg(primary.opacity(0.18)).border_2().border_color(primary)
                })
                .on_drop(cx.listener(move |this, d: &DraggedTab, window, cx| {
                    cx.stop_propagation();
                    this.drop_tab_into_split(d.ix, axis, first_side, window, cx);
                }))
        };
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(content)
            .child(zone("drop-split-left", SplitAxis::Horizontal, true, |d| d.left_0().top_0().bottom_0().w(relative(0.22)), cx))
            .child(zone("drop-split-right", SplitAxis::Horizontal, false, |d| d.right_0().top_0().bottom_0().w(relative(0.22)), cx))
            .child(zone("drop-split-top", SplitAxis::Vertical, true, |d| d.top_0().left(relative(0.22)).right(relative(0.22)).h(relative(0.24)), cx))
            .child(zone("drop-split-bottom", SplitAxis::Vertical, false, |d| d.bottom_0().left(relative(0.22)).right(relative(0.22)).h(relative(0.24)), cx))
            .into_any_element()
    }

    fn render_center(&self, cx: &mut Context<Self>) -> AnyElement {
        let _part = crate::perf::part("ws:center");
        let tab = &self.tabs[self.active];
        if !tab.layout.is_split() {
            // One pane is always the side copied from.
            tab.active().update(cx, |pane, cx| pane.set_side_active(true, cx));
            let view = self.pane_view(tab.active(), cx);
            let single = div().flex_1().min_w_0().h_full().overflow_hidden().bg(crate::glass::files(cx)).child(view).into_any_element();
            return self.wrap_tab_split_drop_zones(single, cx);
        }
        // Two panes side by side have a divider to drag and say which is the
        // source; any other tree is drawn leaf by leaf.
        let (Some(share), &[left, right]) = (tab.layout.dual_ratio(), tab.layout.ids().as_slice()) else {
            let tree_el = self.render_split_node(tab.layout.tree(), &tab.layout, cx);
            return self.wrap_tab_split_drop_zones(tree_el, cx);
        };
        let center_box = self.center_box.clone();
        // A saved 15/85 split may leave one side too narrow: each keeps
        // PANE_MIN_W while the two fit (the saved share stays).
        let split = visible_split(share, f32::from(center_box.get().size.width) / crate::ui::scale());
        let dual = h_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(canvas(move |b, _, _| center_box.set(b), |_, _, _, _| {}).absolute().size_full())
            .child(
                div()
                    .h_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .w(relative(split))
                    .child(self.render_side(left, cx)),
            )
            .child(self.render_splitter(Splitter::Dual, cx))
            .child(
                div()
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.render_side(right, cx)),
            )
            .into_any_element();
        self.wrap_tab_split_drop_zones(dual, cx)
    }

    /// Per-pane tabs: the tab strip of one side.
    fn render_side_tabs(&self, side: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (bar_bg, active_bg, hover_bg, border, fg, muted, primary) = (
            crate::glass::title(theme.title_bar, cx),
            theme.accent,
            theme.list_hover,
            theme.border,
            theme.foreground,
            theme.muted_foreground,
            theme.primary,
        );
        let mut row = h_flex()
            .id(("side-tabs", side))
            .w_full()
            .px_1p5()
            .py_1()
            .gap_1()
            .items_center()
            .bg(bar_bg)
            .border_b_1()
            .border_color(border)
            .overflow_x_scroll();
        for (ix, pane) in self.side_tabs[side].iter().enumerate() {
            let active = ix == self.side_active[side];
            let title = pane.read(cx).title();
            row = row.child(
                h_flex()
                    .id(("side-tab", side * 1000 + ix))
                    .flex_shrink_0()
                    .h(crate::ui::s(24.))
                    .pl_2()
                    .pr_1()
                    .gap_1()
                    .items_center()
                    .rounded_md()
                    .max_w(crate::ui::s(180.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active { border } else { transparent_black() })
                    .bg(if active { active_bg } else { transparent_black() })
                    .text_xs()
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { fg } else { muted })
                    .when(!active, |d| d.hover(move |s| s.bg(hover_bg).text_color(fg)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.activate_side(side, ix, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_side_tab(side, ix, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                            this.open_side_tab_menu(side, ix, ev.position, window, cx);
                        }),
                    )
                    .child(
                        Icon::new(IconName::Folder)
                            .size_3()
                            .text_color(if active { primary } else { muted }),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .when_some(
                        self.hop_hint_for(&HopTarget::SideTab { side, ix }),
                        |d, code| d.child(hop_badge(&code, cx)),
                    )
                    .child(
                        h_flex()
                            .id(("close-side-tab", side * 1000 + ix))
                            .role(Role::Button)
                            .aria_label(tr("Закрыть вкладку"))
                            .size(crate::ui::s(16.))
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_color(muted)
                            .hover(move |s| s.bg(hover_bg).text_color(fg))
                            .tooltip(|window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(tr("Закрыть вкладку")).build(window, cx)
                            })
                            .child(Icon::new(IconName::Close).size_3())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.close_side_tab(side, ix, window, cx);
                                }),
                            ),
                    ),
            );
        }
        row.child(
            Button::new(("side-new-tab", side))
                .ghost()
                .xsmall()
                .icon(IconName::Plus)
                .named_tooltip(tr("Новая вкладка"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_sides(side == 1);
                    this.on_new_tab(&NewTab, window, cx)
                })),
        )
        .into_any_element()
    }

    /// A thin vertical divider: drag to resize, double click to reset.
    fn render_splitter(&self, which: Splitter, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, hover) = (theme.border, theme.primary);
        let active = self.dragging.is_some_and(|d| d.0 == which);
        let horizontal = which == Splitter::PreviewBottom;
        // The side panel and the preview have an edge of their own.
        let line = if active {
            hover
        } else if matches!(which, Splitter::Sidebar | Splitter::Preview) {
            transparent_black()
        } else {
            border
        };
        div()
            .id(match which {
                Splitter::Sidebar => "split-sidebar",
                Splitter::Preview => "split-preview",
                Splitter::PreviewBottom => "split-preview-bottom",
                Splitter::Dual => "split-dual",
            })
            .flex_shrink_0()
            .flex()
            .when(!horizontal, |d| {
                d.w(crate::ui::s(SPLITTER_W))
                    .h_full()
                    .cursor_col_resize()
                    .justify_center()
                    .child(div().w(px(1.)).h_full().bg(line))
            })
            .when(horizontal, |d| {
                d.h(crate::ui::s(SPLITTER_W))
                    .w_full()
                    .cursor_row_resize()
                    .flex_col()
                    .justify_center()
                    .child(div().h(px(1.)).w_full().bg(line))
            })
            .hover(move |s| s.bg(hover.opacity(0.25)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if ev.click_count == 2 {
                        match which {
                            Splitter::Sidebar => this.sidebar_w = SIDEBAR_W,
                            Splitter::Preview => this.preview_w = PREVIEW_W,
                            Splitter::PreviewBottom => this.preview_h = PREVIEW_H,
                            Splitter::Dual => this.set_dual_split(0.5),
                        }
                        this.dragging = None;
                        this.schedule_save(cx);
                    } else {
                        let value = match which {
                            Splitter::Sidebar => this.sidebar_w,
                            Splitter::Preview => this.preview_w,
                            Splitter::PreviewBottom => visible_bottom_height(
                                this.preview_h,
                                f32::from(this.body_box.get().size.height) / crate::ui::scale(),
                                this.per_pane,
                            ),
                            Splitter::Dual => visible_split(this.tabs[this.active].layout.dual_ratio().unwrap_or(this.split), f32::from(this.center_box.get().size.width) / crate::ui::scale()),
                        };
                        let at = if which == Splitter::PreviewBottom { ev.position.y } else { ev.position.x };
                        this.dragging = Some((which, f32::from(at), value));
                    }
                    cx.notify();
                }),
            )
    }

    /// The left pane's share, the same in every tab with two panes side by side.
    fn set_dual_split(&mut self, share: f32) {
        self.split = share;
        for tab in &mut self.tabs {
            tab.layout.set_dual_ratio(share);
        }
    }

    fn on_drag_splitter(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Guard against stuck GPUI drags when MouseUp was lost (e.g. external app
        // stole focus on double-click, or TitleBar swallowed WM_LBUTTONUP on a tab).
        if ev.pressed_button != Some(MouseButton::Left) && cx.has_active_drag() {
            self.tab_drag = None;
            cx.stop_active_drag(window);
            cx.notify();
        }
        let Some((which, start_x, start)) = self.dragging else { return };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.dragging = None;
            self.schedule_save(cx);
            cx.notify();
            return;
        }
        let x = f32::from(ev.position.x);
        let width = f32::from(window.viewport_size().width);
        let height = f32::from(window.viewport_size().height);
        let sc = crate::ui::scale();
        match which {
            Splitter::PreviewBottom => {
                let y = f32::from(ev.position.y);
                self.preview_h = (start - (y - start_x) / sc).clamp(120., (height * 0.75 / sc).max(120.));
            }
            Splitter::Sidebar => self.sidebar_w = (start + (x - start_x) / sc).clamp(SIDEBAR_MIN_W, (width * 0.5 / sc).max(SIDEBAR_MIN_W)),
            Splitter::Preview => self.preview_w = (start - (x - start_x) / sc).clamp(180., (width * 0.7 / sc).max(180.)),
            Splitter::Dual => {
                // The share at the grab plus the pointer's way over the
                // measured width of the two panes; limits after that.
                let center = f32::from(self.center_box.get().size.width).max(1.);
                self.set_dual_split((start + (x - start_x) / center).clamp(0.15, 0.85));
            }
        }
        cx.notify()
    }

    fn on_drag_vertical_tabs(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((start_y, start)) = self.vertical_tabs_drag else { return };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.vertical_tabs_drag = None;
            cx.notify();
            return;
        }
        let sc = crate::ui::scale();
        let y = f32::from(ev.position.y);
        self.vertical_tabs_h = (start + (y - start_y) / sc).clamp(VERTICAL_TABS_MIN_H, VERTICAL_TABS_MAX_H);
        cx.notify()
    }

    /// One side in dual mode: path strip (classic highlight or Canvas-First 2px top accent bar).
    fn render_side(&self, id: PaneId, cx: &mut Context<Self>) -> AnyElement {
        let layout = &self.tabs[self.active].layout;
        let Some(pane) = layout.get(id) else { return div().into_any_element() };
        let (active, side) = (layout.active_id() == id, usize::from(layout.first() != pane));
        let theme = cx.theme();
        let (border, fg, muted, primary, bg) = (
            theme.border,
            theme.foreground,
            theme.muted_foreground,
            theme.primary,
            crate::glass::panel(cx),
        );
        let pane_ref = pane.read(cx);
        // A real folder: its parent may be cut, its own name always shows.
        // Pages of the app (home, disk usage, downloads, network) by name.
        let p = &pane_ref.path;
        let page = pane_ref.is_search()
            || fs::is_home(p)
            || crate::disk_usage::is_page(p)
            || crate::downloads_ui::is_page(p)
            || crate::gvfs::is_uri(p)
            || crate::cloud_vfs::is_cloud(p);
        let (parent, last) = if page {
            (String::new(), pane_ref.title())
        } else {
            match (p.parent(), p.file_name()) {
                (Some(dir), Some(name)) => {
                    let dir = dir.to_string_lossy();
                    let sep = if dir.ends_with(std::path::MAIN_SEPARATOR) { "" } else { std::path::MAIN_SEPARATOR_STR };
                    (format!("{dir}{sep}"), name.to_string_lossy().into_owned())
                }
                _ => (String::new(), p.to_string_lossy().into_owned()),
            }
        };
        let target = pane.clone();
        pane.update(cx, |pane, cx| pane.set_side_active(active, cx));
        let view = self.pane_view(pane, cx);
        v_flex()
            .size_full()
            .min_w_0()
            .h_full()
            .when(self.per_pane, |d| d.child(self.render_side_tabs(side, cx)))
            .child(div().h(crate::ui::s(2.)).w_full().flex_shrink_0().bg(if active { primary } else { transparent_black() }))
            .child(
                div()
                    .id(("side", pane.entity_id()))
                    .h(crate::ui::s(24.))
                    .flex_shrink_0()
                    .px_2()
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .bg(bg)
                    .gap_2()
                    .text_xs()
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { fg } else { muted })
                    .child(div().min_w_0().truncate().child(parent))
                    .child(div().flex_shrink_0().max_w(relative(0.7)).truncate().child(last))
                    .child(div().flex_1())
                    // In words too: which side is copied from, which to.
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(if active { primary } else { muted })
                            .child(if active { tr("● источник") } else { tr("цель F5/F6") }),
                    )
                    .when(!self.per_pane, |d| d.child(self.render_pane_close(id, cx)))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        target.update(cx, |pane, cx| pane.focus(window, cx));
                    }),
            )
            .child(div().flex_1().min_h_0().overflow_hidden().child(view))
            .into_any_element()
    }
}

#[path = "workspace_commands.rs"]
mod commands;
#[path = "workspace_sidebar.rs"]
mod sidebar;

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        prof_scope!("workspace render");
        // Each window is drawn on its own: its panes and icons in this frame
        // take its monitor's scale factor, not that of the last window.
        crate::ui::set_dpi(window.scale_factor());
        if window.is_window_active() {
            crate::ui::set_active_window(window.window_handle().window_id().as_u64());
        }
        let _part = crate::perf::part("workspace");
        let _frame = crate::perf::frame();
        // FOLDERFOX_PERF_SPIN=1: redraw every frame (measuring without input).
        // FOLDERFOX_PERF_SPIN=pane asks the active pane instead (as row hover does).
        if crate::perf::spin().is_some_and(|v| v != "pane") {
            window.request_animation_frame();
        }
        crate::glass::sync(&mut self.glass_seen, window, cx);
        // The search field says where it looks: the active folder and below.
        // Only the folder walks are bound to it; an index looks everywhere,
        // and Auto picks one of the two per search.
        let here = self.pane().read(cx).path.clone();
        let engine = crate::settings::General::get(cx).search_engine();
        if (here.clone(), engine) != self.search_scope {
            use crate::everything::Engine;
            let hint = match engine {
                Engine::Builtin | Engine::Fzf if !fs::is_home(&here) => trf("Поиск в «{}»", &[&fs::display_name(&here)]),
                Engine::Index | Engine::FolderFox => tr("Поиск по индексу").to_string(),
                _ => tr("Поиск").to_string(),
            };
            self.search.update(cx, |s, cx| s.set_placeholder(hint, window, cx));
            self.search_scope = (here, engine);
        }
        #[cfg(debug_assertions)]
        self.debug_open(window, cx);
        let show_perf = crate::settings::General::get(cx).show_perf;
        if show_perf && self._perf_task.is_none() {
            self._perf_task = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        } else if !show_perf && self._perf_task.is_some() {
            self._perf_task = None;
        }
        let jobs = {
            let _p = crate::perf::part("ws:jobs");
            self.render_jobs(window, cx)
        };
        let summary = {
            let _p = crate::perf::part("ws:summary");
            let mut text = self.pane().read(cx).summary(cx);
            // With two panes F5 copies, not refreshes: say where to.
            let tab = &self.tabs[self.active];
            if let Some(other) = tab.inactive()
                && tab.active().read(cx).selection_count() > 0
            {
                let key = keymap::shortcut("CopyOrRefresh", cx);
                let dest = other.read(cx).path.clone();
                if !key.is_empty() && !fs::is_home(&dest) && !crate::gvfs::is_uri(&dest) {
                    text = format!("{text} · {}", trf("{} — копировать в «{}»", &[&key, &fs::display_name(&dest)]));
                }
            }
            text
        };
        let theme = cx.theme();
        let (bg, fg, border, muted, hover) =
            (crate::glass::canvas(cx), theme.foreground, theme.border, theme.muted_foreground, theme.list_hover);
        let status_bg = crate::glass::status(cx);

        let tab_menu = self.tab_menu.as_ref().map(|m| {
            let win = window.bounds().size;
            deferred(
                anchored().child(
                    div().w(win.width).h(win.height).on_scroll(|_, _, cx| cx.stop_propagation()).child(
                        anchored()
                            .position(m.pos)
                            .snap_to_window_with_margin(crate::ui::s(8.))
                            .anchor(Anchor::TopLeft)
                            .child(crate::motion::pop(("tab-menu-in", m.menu.entity_id()), div().child(m.menu.clone()))),
                    ),
                ),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
        });
        let history_menu = self.history_menu.as_ref().map(|m| {
            let win = window.bounds().size;
            deferred(
                anchored().child(
                    div().w(win.width).h(win.height).on_scroll(|_, _, cx| cx.stop_propagation()).child(
                        anchored()
                            .position(m.pos)
                            .snap_to_window_with_margin(crate::ui::s(8.))
                            .anchor(Anchor::TopLeft)
                            .child(crate::motion::pop(("history-menu-in", m.menu.entity_id()), div().child(m.menu.clone()))),
                    ),
                ),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
        });
        let drive_menu = self.drive_menu.as_ref().map(|m| {
            let win = window.bounds().size;
            deferred(
                anchored().child(
                    div().w(win.width).h(win.height).on_scroll(|_, _, cx| cx.stop_propagation()).child(
                        anchored()
                            .position(m.pos)
                            .snap_to_window_with_margin(crate::ui::s(8.))
                            .anchor(Anchor::TopLeft)
                            .child(crate::motion::pop(("drive-menu-in", m.menu.entity_id()), div().child(m.menu.clone()))),
                    ),
                ),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
        });

        let root = v_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .relative()
            .children(crate::glass::layer(window, cx))
            .key_context(CONTEXT)
            .track_focus(&self.hop_focus)
            .capture_key_down(cx.listener(Self::on_fullscreen_key))
            .capture_key_down(cx.listener(Self::on_hop_key))
            .on_action(cx.listener(Self::on_open_workspaces))
            .on_action(cx.listener(Self::on_toggle_hop_mode))
            .on_action(cx.listener(Self::on_new_tab))
            .on_action(cx.listener(Self::on_new_window))
            .on_action(cx.listener(Self::on_move_tab))
            .on_action(cx.listener(Self::on_open_in_new_tab))
            .on_action(cx.listener(Self::on_swap_panes))
            .on_action(cx.listener(Self::on_sync_other_pane))
            .on_action(cx.listener(Self::on_open_in_other_pane))
            .on_action(cx.listener(Self::on_type_path))
            .on_action(cx.listener(Self::on_close_tab))
            .on_action(cx.listener(Self::on_reopen_tab))
            .on_action(cx.listener(|this, _: &SearchTabs, window, cx| this.open_tab_search(window, cx)))
            .on_action(cx.listener(|this, _: &PinTab, _, cx| {
                let active = this.active;
                this.toggle_pin_tab(active, cx);
            }))
            .on_action(cx.listener(|this, _: &RenameTab, window, cx| {
                let active = this.active;
                this.rename_tab_dialog(active, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseDuplicateTabs, window, cx| {
                this.close_duplicate_tabs(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitHorizontal, window, cx| {
                let path = this.pane().read(cx).path.clone();
                this.split_active_pane(folderfox_core::split_tree::SplitAxis::Horizontal, path, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitVertical, window, cx| {
                let path = this.pane().read(cx).path.clone();
                this.split_active_pane(folderfox_core::split_tree::SplitAxis::Vertical, path, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseSplitPane, window, cx| {
                let id = this.tabs[this.active].layout.active_id();
                this.close_split_pane(id, window, cx);
            }))
            .on_action(cx.listener(Self::on_next_tab))
            .on_action(cx.listener(Self::on_prev_tab))
            .on_action(cx.listener(Self::on_focus_address))
            .on_action(cx.listener(Self::on_goto_clipboard_path))
            .on_action(cx.listener(Self::on_focus_next_region))
            .on_action(cx.listener(Self::on_focus_prev_region))
            .on_action(cx.listener(Self::on_focus_filter))
            .on_action(cx.listener(Self::on_toggle_dual))
            .on_action(cx.listener(Self::on_switch_side))
            .on_action(cx.listener(Self::on_switch_side_prev))
            .on_action(cx.listener(Self::on_copy_or_refresh))
            .on_action(cx.listener(Self::on_move_to_other))
            .on_action(cx.listener(Self::on_toggle_preview))
            .on_action(cx.listener(Self::on_focus_search))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_create_test_data))
            .on_action(cx.listener(Self::on_pin_folder))
            .on_action(cx.listener(Self::on_quick_jump))
            .on_action(cx.listener(Self::on_open_semantic_search))
            .on_action(cx.listener(Self::on_palette))
            .on_action(cx.listener(Self::on_open_terminal))
            .on_action(cx.listener(Self::on_compare))
            .on_action(cx.listener(Self::on_find_duplicates))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_redo))
            .on_action(cx.listener(|this, _: &ToggleFolderSizes, _, cx| {
                this.pane().clone().update(cx, |p, cx| p.toggle_folder_sizes(cx));
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.set_ui_scale(Some(this.ui_scale + 0.1), cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.set_ui_scale(Some(this.ui_scale - 0.1), cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, window, cx| {
                this.set_ui_scale(None, cx);
                // Auto is a different size on every display: say which.
                let pct = (this.ui_scale * 100.).round() as u32;
                window.push_notification(trf("Автомасштаб интерфейса: {}%", &[&pct]), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleFilters, _, cx| {
                this.show_filters = !this.show_filters;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleFocusMode, _, cx| {
                this.focus_mode = !this.focus_mode;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleRail, _, cx| {
                this.rail_collapsed = !this.rail_collapsed;
                this.schedule_save(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &OpenQuickCompare, window, cx| {
                let t = &this.tabs[this.active];
                let left = t.left.read(cx).path.clone();
                let right = t
                    .right
                    .as_ref()
                    .map(|r| r.read(cx).path.clone())
                    .unwrap_or_else(|| left.clone());
                crate::compare_ui::open(left, right, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CompareFiles, window, cx| {
                let active_files = this.pane().read(cx).selected_local_files(3);
                if active_files.len() == 2 {
                    crate::file_compare_ui::open(active_files[0].clone(), active_files[1].clone(), window, cx);
                    return;
                }
                let t = &this.tabs[this.active];
                if let Some(right_pane) = &t.right {
                    let pick_one = |pane: &Entity<FilePane>| -> Option<PathBuf> {
                        let p = pane.read(cx);
                        p.selected_local_files(1).into_iter().next().or_else(|| {
                            p.cursor_item()
                                .filter(|(path, e)| !e.is_dir && !crate::cloud_vfs::is_cloud(path))
                                .map(|(path, _)| path)
                        })
                    };
                    if let (Some(l), Some(r)) = (pick_one(&t.left), pick_one(right_pane)) {
                        crate::file_compare_ui::open(l, r, window, cx);
                        return;
                    }
                }
                window.push_notification(
                    tr("Выберите 2 файла в панели или по одному файлу в обеих панелях"),
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &OpenSmartCollections, window, cx| {
                #[cfg(feature = "dev")]
                {
                    let dir = this.pane().read(cx).path.clone();
                    crate::collections_ui::open(dir, window, cx);
                }
                #[cfg(not(feature = "dev"))]
                let _ = (this, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenCustomActions, window, cx| {
                let sel = this.pane().read(cx).selected_paths().into_iter().next();
                crate::custom_actions_ui::open(sel, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenTimeMachine, window, cx| {
                let dir = this.pane().read(cx).path.clone();
                crate::time_machine_ui::open(dir, window, cx);
            }))
            .on_action(cx.listener(|_, _: &OpenDesignGallery, window, cx| {
                #[cfg(feature = "dev")]
                crate::design::gallery::open(window, cx);
                #[cfg(not(feature = "dev"))]
                let _ = (window, cx);
            }))
            .on_action(cx.listener(Self::on_open_disk_usage))
            .on_action(cx.listener(Self::on_open_downloads))
            .on_action(cx.listener(Self::on_open_shelf))
            .on_action(cx.listener(Self::on_open_organizer))
            .on_action(cx.listener(|_, _: &OpenPropChooser, window, cx| {
                crate::prop_chooser::open(window, cx);
            }))
            .on_action(cx.listener(Self::on_open_git))
            .on_action(cx.listener(|this, _: &OpenRecycleBin, window, cx| {
                this.navigate(PathBuf::from(crate::trash::URI), window, cx);
            }))
            .on_action(cx.listener(Self::on_open_clouds))
            .on_action(cx.listener(Self::on_open_localsend))
            .on_action(cx.listener(|_, _: &OpenSpeedTest, window, cx| {
                crate::speedtest::open(window, cx);
            }))
            // Side buttons outside a pane (sidebar, toolbar): the active pane.
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| {
                    this.pane().clone().update(cx, |pane, cx| pane.go_back(window, cx));
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, window, cx| {
                    this.pane().clone().update(cx, |pane, cx| pane.go_forward(window, cx));
                }),
            )
            .on_mouse_move(cx.listener(Self::on_drag_splitter))
            // A tab dragged anywhere (fires in the capture phase, also while
            // the cursor is outside the window).
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<DraggedTab>, window, cx| {
                if ev.event.pressed_button != Some(MouseButton::Left) {
                    this.tab_drag = None;
                    cx.stop_active_drag(window);
                    cx.notify();
                    return;
                }
                this.tab_drag = Some(ev.drag(cx).ix);
            }))
            .on_drag_move(cx.listener(|_this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                if ev.event.pressed_button != Some(MouseButton::Left) {
                    cx.stop_active_drag(window);
                    cx.notify();
                }
            }))
            // A tab released outside the window becomes a window of its own.
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, window, cx| {
                    let Some(ix) = this.tab_drag.take() else { return };
                    let inside = Bounds::new(Point::default(), window.bounds().size).contains(&ev.position);
                    if !inside && cx.has_active_drag() {
                        this.move_tab_to_new_window(ix, window, cx);
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.tab_drag = None;
                    if this.dragging.take().is_some() {
                        this.schedule_save(cx);
                        cx.notify();
                    }
                }),
            )
            // Tabs live in the window's title bar, next to the window buttons;
            // with tabs per pane each side has its own strip instead.
            .child(TitleBar::new().pl_1().map(|bar| {
                // Browser-style tabs need a darker strip for the active sheet
                // to stand out from, with no line between it and the toolbar.
                let style = crate::settings::General::get(cx).ui.tab_style;
                let vertical = style == "vertical";
                let browser = style != "pills" && !vertical;
                let bar = if browser && !self.per_pane {
                    // Taller than the stock 34 px so the sheet has air above it.
                    bar.h(crate::ui::s(40.)).bg(crate::glass::title(chrome_bg(cx.theme().background), cx)).border_b_0()
                } else if !self.per_pane {
                    bar.h(crate::ui::s(34.).max(px(34.)))
                } else {
                    bar
                };
                if self.per_pane || vertical {
                    bar.child(div().px_2().text_sm().text_color(muted).child("FolderFox"))
                } else {
                    bar.child(self.render_tabs(window, cx))
                }
            }))
            .map(|root| {
                if let Some(settings) = self.settings_view.clone() {
                    return root.child(div().flex_1().min_h_0().w_full().overflow_hidden().child(settings));
                }
                let ui = crate::settings::General::get(cx).ui;
                let focus = self.focus_mode;
                // Room for the lists first (`FEN-021.1` / DESIGN_SPEC §6.9), in
                // design px after the UI scale: each list wants PANE_MIN_W.
                // Short of it the sidebar folds into the 48px rail, then the
                // preview moves under the lists; both only for as long as the
                // window is that narrow, the saved choices stay.
                let width = f32::from(window.viewport_size().width) / crate::ui::scale();
                let lists = self.tabs[self.active].layout.columns() as f32;
                let need = lists * PANE_MIN_W + (lists - 1.) * SPLITTER_W;
                let vertical_tabs = ui.tab_style == "vertical" && !self.per_pane;
                let sidebar = ui.show_sidebar && !focus;
                // Vertical tabs stay reachable when the sidebar is off.
                let tabs_rail_alone = vertical_tabs && !sidebar && !focus;
                let preview_right = self.preview.is_some() && !self.preview_bottom;
                let preview_w = if preview_right { self.preview_w + SPLITTER_W } else { 0. };
                let narrow = width < 720.
                    || (sidebar && width - (self.sidebar_w + SPLITTER_W) - preview_w < need)
                    || (tabs_rail_alone && width - 48. - preview_w < need);
                let effective_rail = self.rail_collapsed || narrow;
                let left_w = if tabs_rail_alone {
                    48.
                } else if !sidebar {
                    0.
                } else if effective_rail {
                    48.
                } else {
                    self.sidebar_w + SPLITTER_W
                };
                let preview_down = self.preview_bottom || (preview_right && width - left_w - preview_w < need);
                // The strip/peek can vanish under the pointer (Alt+Shift+R, focus
                // mode, window width) without a hover-out event; forget the hover
                // state then, or the peek reopens stuck the next time.
                if !(ui.show_sidebar && !focus && effective_rail && ui.sidebar_hover)
                    && (self.sidebar_peek || self.peek_over != [false; 2])
                {
                    self.sidebar_peek = false;
                    self.peek_over = [false; 2];
                    self._peek_task = None;
                }
                root.child(self.render_toolbar(width, cx))
                    .when(ui.command_bar && !focus && !crate::disk_usage::is_page(&self.pane().read(cx).path) && !crate::downloads_ui::is_page(&self.pane().read(cx).path), |d| d.child(self.render_command_bar(window, cx)))
                    .when(self.show_filters && !focus, |d| d.child(self.render_filter_bar(cx)))
                    .child(
                        h_flex()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child({
                                let body_box = self.body_box.clone();
                                canvas(move |b, _, _| body_box.set(b), |_, _, _, _| {}).absolute().size_full()
                            })
                            .when(tabs_rail_alone, |row| {
                                row.child(
                                    v_flex()
                                        .id("vertical-tabs-rail")
                                        .w(crate::ui::s(48.))
                                        .h_full()
                                        .flex_shrink_0()
                                        .bg(status_bg)
                                        .border_r_1()
                                        .border_color(border)
                                        .items_center()
                                        .pt_2()
                                        .child(
                                            div()
                                                .w(crate::ui::s(31.))
                                                .flex_shrink_0()
                                                .overflow_hidden()
                                                .child(self.render_vertical_tabs_section(true, cx)),
                                        ),
                                )
                            })
                            .when(ui.show_sidebar && !focus && effective_rail && ui.sidebar_hover, |row| {
                                row.relative().child(self.render_sidebar_strip(window, cx))
                            })
                            .when(ui.show_sidebar && !focus && !(effective_rail && ui.sidebar_hover), |row| {
                                if effective_rail {
                                    let on_home = fs::is_home(&self.pane().read(cx).path) && !self.pane().read(cx).is_search();
                                    let shelf_n = crate::shelf::count(cx);
                                    row.child(
                                        v_flex()
                                            .id("folderfox-rail")
                                            .w(crate::ui::s(48.))
                                            .h_full()
                                            .flex_shrink_0()
                                            .bg(status_bg)
                                            .border_r_1()
                                            .border_color(border)
                                            .items_center()
                                            .py_2()
                                            .gap_1()
                                            .child(
                                                Button::new("rail-expand")
                                                    .ghost()
                                                    .small()
                                                    .icon(Icon::new(IconName::PanelLeftOpen))
                                                    .named_tooltip(trf(
                                                        "Развернуть панель  {}",
                                                        &[&keymap::shortcut("ToggleRail", cx)],
                                                    ))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.rail_collapsed = false;
                                                        this.schedule_save(cx);
                                                        cx.notify();
                                                    })),
                                            )
                                            .when(vertical_tabs, |d| {
                                                d.child(div().w(crate::ui::s(20.)).h(px(1.)).my_1().bg(border))
                                                    .child(
                                                        div()
                                                            .w(crate::ui::s(31.))
                                                            .flex_shrink_0()
                                                            .overflow_hidden()
                                                            .child(self.render_vertical_tabs_section(true, cx)),
                                                    )
                                                    .child(div().w(crate::ui::s(20.)).h(px(1.)).my_1().bg(border))
                                            })
                                            .child(
                                                div()
                                                    .w_full()
                                                    .flex()
                                                    .justify_center()
                                                    .border_l_2()
                                                    .border_color(if on_home { cx.theme().primary } else { transparent_black() })
                                                    .child(
                                                        Button::new("rail-home")
                                                            .ghost()
                                                            .small()
                                                            .selected(on_home)
                                                            .icon(Lucide::House)
                                                            .named_tooltip(tr("Главная"))
                                                            .on_click(cx.listener(|this, _, window, cx| {
                                                                this.navigate(PathBuf::from(fs::HOME), window, cx);
                                                            })),
                                                    ),
                                            )
                                            .child(
                                                Button::new("rail-search")
                                                    .ghost()
                                                    .small()
                                                    .icon(Lucide::Command)
                                                    .named_tooltip(trf("Палитра команд ({})", &[&keymap::shortcut("OpenPalette", cx)]))
                                                    .on_click(cx.listener(|_, _, window, cx| {
                                                        window.dispatch_action(Box::new(OpenPalette), cx);
                                                    })),
                                            )
                                            .child(div().w(crate::ui::s(20.)).h(px(1.)).my_1().bg(border))
                                            .when(ui.feat_shelf, |d| {
                                                d.child(
                                                    Button::new("rail-shelf")
                                                        .ghost()
                                                        .small()
                                                        .selected(shelf_n > 0)
                                                        .icon(Lucide::Layers)
                                                        .named_tooltip(trf("Полка  {}", &[&keymap::shortcut("OpenShelf", cx)]))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.on_open_shelf(&OpenShelf, window, cx);
                                                        })),
                                                )
                                            })
                                            .when(ui.feat_git, |d| {
                                                d.child(
                                                    Button::new("rail-git")
                                                        .ghost()
                                                        .small()
                                                        .icon(Lucide::GitBranch)
                                                        .named_tooltip(trf("Git-репозиторий  {}", &[&keymap::shortcut("OpenGitPanel", cx)]))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.on_open_git(&OpenGitPanel, window, cx);
                                                        })),
                                                )
                                            })
                                            .when(crate::downloads_ui::offered(cx), |d| {
                                                d.child(
                                                    Button::new("rail-downloads")
                                                        .ghost()
                                                        .small()
                                                        .icon(Lucide::Download)
                                                        .named_tooltip(trf("Загрузки  {}", &[&keymap::shortcut("OpenDownloads", cx)]))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.on_open_downloads(&OpenDownloads, window, cx);
                                                        })),
                                                )
                                            })
                                            .when(ui.feat_disk_usage, |d| {
                                                d.child(
                                                    Button::new("rail-disk")
                                                        .ghost()
                                                        .small()
                                                        .icon(Lucide::ChartPie)
                                                        .named_tooltip(trf("Анализ диска  {}", &[&keymap::shortcut("OpenDiskUsage", cx)]))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.on_open_disk_usage(&OpenDiskUsage, window, cx);
                                                        })),
                                                )
                                            })
                                            .when(ui.feat_clouds, |d| {
                                                d.child(
                                                    Button::new("rail-clouds")
                                                        .ghost()
                                                        .small()
                                                        .icon(Lucide::Cloud)
                                                        .named_tooltip(tr("Облака и FTP"))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.on_open_clouds(&OpenCloudManager, window, cx);
                                                        })),
                                                )
                                            })
                                            .when(ui.feat_localsend, |d| {
                                                d.child(
                                                    Button::new("rail-localsend")
                                                        .ghost()
                                                        .small()
                                                        .icon(Lucide::Send)
                                                        .named_tooltip(tr("LocalSend (LAN)"))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.on_open_localsend(&OpenLocalSend, window, cx);
                                                        })),
                                                )
                                            })
                                            .child(div().flex_1())
                                            .child(
                                                Button::new("rail-settings")
                                                    .ghost()
                                                    .small()
                                                    .icon(Icon::new(IconName::Settings))
                                                    .named_tooltip(tr("Настройки"))
                                                    .on_click(cx.listener(|_, _, window, cx| {
                                                        window.dispatch_action(Box::new(OpenSettings), cx);
                                                    })),
                                            ),
                                    )
                                } else {
                                    row.child(self.render_sidebar(window, cx))
                                        .child(self.render_splitter(Splitter::Sidebar, cx))
                                }
                            })
                            .map(|row| match self.preview.clone().filter(|_| !focus) {
                                Some(preview) if preview_down => {
                                    // The saved height, but never so much that the lists
                                    // lose their header and three rows; too little room
                                    // for even a small preview: none this frame.
                                    let body = f32::from(self.body_box.get().size.height) / crate::ui::scale();
                                    let preview_h = visible_bottom_height(self.preview_h, body, self.per_pane);
                                    if preview_h < 80. {
                                        return row.child(self.render_center(cx));
                                    }
                                    row.child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .h_full()
                                        .child(div().flex_1().min_h_0().flex().child(self.render_center(cx)))
                                        .child(self.render_splitter(Splitter::PreviewBottom, cx))
                                        .child(
                                            div()
                                                .h(crate::ui::s(preview_h))
                                                .w_full()
                                                .flex_shrink_0()
                                                .overflow_hidden()
                                                .child(cached_view(preview)),
                                        ),
                                )
                                }
                                Some(preview) => row
                                    .child(self.render_center(cx))
                                    .child(self.render_splitter(Splitter::Preview, cx))
                                    .child(
                                        div()
                                            .w(crate::ui::s(self.preview_w))
                                            .h_full()
                                            .flex_shrink_0()
                                            .overflow_hidden()
                                            .child(cached_view(preview)),
                                    ),
                                None => row.child(self.render_center(cx)),
                            })
                            // Last child, so it paints over the files.
                            .when(ui.show_sidebar && !focus && effective_rail && ui.sidebar_hover && self.sidebar_peek, |row| {
                                row.child(self.render_sidebar_peek(window, cx))
                            }),
                    )
                    .children(jobs)
                    .when(ui.show_status_bar && !focus, |root| {
                        let shelf_n = crate::shelf::count(cx);
                        root.child(
                            h_flex()
                                .px_2()
                                .py_1()
                                .bg(status_bg)
                                .border_t_1()
                                .border_color(border)
                                .text_xs()
                                .text_color(muted)
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("settings")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Settings)
                                        .named_tooltip(trf("Настройки  {}", &[&keymap::shortcut("OpenSettings", cx)]))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.on_open_settings(&OpenSettings, window, cx)
                                        })),
                                )
                                .child(div().flex_1().min_w_0().truncate().child(summary))
                                .when(ui.feat_shelf && shelf_n > 0, |d| {
                                    d.child(
                                        Button::new("status-shelf-chip")
                                            .ghost()
                                            .xsmall()
                                            .icon(Lucide::Layers)
                                            .label(trf("Полка: {}", &[&shelf_n]))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.on_open_shelf(&OpenShelf, window, cx);
                                            })),
                                    )
                                })
                                .children(self.render_downloads(cx))
                                .children(crate::updater_ui::badge())
                                .when_some(
                                    (ui.show_status_git && ui.feat_git)
                                        .then(|| self.pane().read(cx).git_branch())
                                        .flatten(),
                                    |d, branch| {
                                        d.child(
                                            h_flex()
                                                .id("status-git-branch")
                                                .flex_shrink_0()
                                                .gap_1()
                                                .items_center()
                                                .px_2()
                                                .py(px(1.))
                                                .rounded_md()
                                                .border_1()
                                                .border_color(border)
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(hover))
                                                .child(Icon::new(Lucide::GitBranch).size_3().text_color(cx.theme().warning))
                                                .child(branch)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    let dir = this.pane().read(cx).path.clone();
                                                    crate::git_ui::open(dir, window, cx);
                                                })),
                                        )
                                    },
                                )
                                .when(show_perf, |d| d.child(div().flex_shrink_0().child(crate::perf::badge())))
                                .when(!ui.command_bar, |d| d
                                // Quick view-mode icons: Table vs Tiles
                                .child({
                                    let grid = self.pane().read(cx).is_grid();
                                    h_flex()
                                        .gap_0p5()
                                        .child(
                                            Button::new("st-view-list")
                                                .ghost()
                                                .xsmall()
                                                .icon(Lucide::List)
                                                .selected(!grid)
                                                .named_tooltip(tr("Таблица"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.pane().clone().update(cx, |p, cx| p.show_table(cx));
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("st-view-grid")
                                                .ghost()
                                                .xsmall()
                                                .icon(Lucide::LayoutGrid)
                                                .selected(grid)
                                                .named_tooltip(tr("Плитка"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.pane().clone().update(cx, |p, cx| p.show_grid(cx));
                                                    cx.notify();
                                                })),
                                        )
                                })
                                // View size (Ctrl+wheel) and the UI scale (click resets).
                                .child({
                                    let max = crate::pane::ZOOM_MAX;
                                    let zoom = self.pane().read(cx).zoom();
                                    let ws = cx.entity().downgrade();
                                    crate::ui::slider(
                                        "zoom-slider",
                                        zoom / max,
                                        crate::ui::s(140.),
                                        Rc::new(move |frac, _, cx| {
                                            // Continuous; only the anchors attract a little.
                                            let level = crate::pane::snap_zoom(frac * max);
                                            let _ = ws.update(cx, |this, cx| {
                                                this.pane().clone().update(cx, |p, cx| p.set_zoom(level, cx));
                                                cx.notify();
                                            });
                                        }),
                                        None,
                                        cx,
                                    )
                                })
                                // The files' size, not the interface scale (that one is in
                                // the settings and on Ctrl+= / Ctrl+-).
                                .child(
                                    Button::new("files-zoom")
                                        .ghost()
                                        .xsmall()
                                        .label(trf("{} пикс.", &[&crate::pane::zoom_px(self.pane().read(cx).zoom())]))
                                        .tooltip(tr("Размер значков: Ctrl+колесо мыши, клик — обычный. Масштаб интерфейса — Ctrl+= / Ctrl+-"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pane().clone().update(cx, |p, cx| p.set_zoom(crate::pane::DEFAULT_ZOOM, cx));
                                            cx.notify();
                                        })),
                                )),
                        )
                    })
            })
            .children(tab_menu)
            .children(history_menu)
            .children(drive_menu)
            .when_some(self.hop_status_banner(cx), |root, banner| root.child(banner))
            // Full-window capture shield while dragging any splitter so fast
            // mouse motion never drops the drag or triggers pane hover work.
            .when(self.dragging.is_some() || self.vertical_tabs_drag.is_some(), |root| {
                let horizontal = match self.dragging {
                    Some((which, ..)) => which == Splitter::PreviewBottom,
                    None => true,
                };
                root.child(
                    div()
                        .id("splitter-drag-shield")
                        .absolute()
                        .inset_0()
                        .when(!horizontal, |d| d.cursor_col_resize())
                        .when(horizontal, |d| d.cursor_row_resize())
                        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                            if this.vertical_tabs_drag.is_some() {
                                this.on_drag_vertical_tabs(ev, cx);
                            } else {
                                this.on_drag_splitter(ev, window, cx);
                            }
                        }))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                let tabs_done = this.vertical_tabs_drag.take().is_some();
                                let split_done = this.dragging.take().is_some();
                                if tabs_done {
                                    cx.notify();
                                }
                                if split_done {
                                    this.schedule_save(cx);
                                    cx.notify();
                                }
                            }),
                        )
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                let tabs_done = this.vertical_tabs_drag.take().is_some();
                                let split_done = this.dragging.take().is_some();
                                if tabs_done {
                                    cx.notify();
                                }
                                if split_done {
                                    this.schedule_save(cx);
                                    cx.notify();
                                }
                            }),
                        ),
                )
            })
            // Painted last: marks the end of the frame for `perf`.
            .child(canvas(|_, _, _| {}, |_, _, _, _| crate::perf::painted()).absolute().size_0());
        // Linux: client-side frame (shadow and resize edges); no-op elsewhere.
        gpui_kit::component::window_border().child(root)
    }
}

impl WorkspacesModal {
    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название рабочего пространства")));
        let _sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => this.save_current(window, cx),
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            }
            _ => {}
        });
        let list = session::load_workspaces();
        let selected = (!list.is_empty()).then_some(0);
        Self { workspace, input, list, selected, error: None, _sub }
    }

    fn save_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.error = Some(tr("Введите название").to_string());
            cx.notify();
            return;
        }
        let snapshot = match self.workspace.update(cx, |ws, cx| ws.capture_named_workspace(&name, cx)) {
            Ok(snapshot) => snapshot,
            Err(_) => return,
        };
        let mut all = session::load_workspaces();
        let Some(ix) = session::upsert_workspace(&mut all, snapshot) else { return };
        if let Err(e) = session::save_workspaces(&all) {
            self.error = Some(trf("Не удалось сохранить: {}", &[&crate::i18n::say(&e)]));
            cx.notify();
            return;
        }
        self.list = all;
        self.selected = Some(ix.min(self.list.len().saturating_sub(1)));
        self.error = None;
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    fn switch_to(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(data) = self.list.get(ix).cloned() else { return };
        window.close_dialog(cx);
        let _ = self.workspace.update(cx, |ws, cx| ws.apply_named_workspace(&data, window, cx));
    }

    fn switch_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.selected {
            self.switch_to(ix, window, cx);
        }
    }

    fn delete_at(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(name) = self.list.get(ix).map(|w| w.name.clone()) else { return };
        let mut all = session::load_workspaces();
        session::remove_workspace(&mut all, &name);
        if let Err(e) = session::save_workspaces(&all) {
            self.error = Some(trf("Не удалось сохранить: {}", &[&crate::i18n::say(&e)]));
            cx.notify();
            return;
        }
        self.list = all;
        self.selected = if self.list.is_empty() {
            None
        } else {
            Some(ix.min(self.list.len() - 1))
        };
        self.error = None;
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev.keystroke.key.as_str() {
            "down" => {
                cx.stop_propagation();
                if !self.list.is_empty() {
                    self.selected = Some(match self.selected {
                        Some(ix) => (ix + 1).min(self.list.len() - 1),
                        None => 0,
                    });
                    cx.notify();
                }
            }
            "up" => {
                cx.stop_propagation();
                if !self.list.is_empty() {
                    self.selected = Some(match self.selected {
                        Some(ix) => ix.saturating_sub(1),
                        None => 0,
                    });
                    cx.notify();
                }
            }
            "enter" => {
                let value = self.input.read(cx).value();
                let typing_name = self.input.read(cx).focus_handle(cx).is_focused(window)
                    && !value.trim().is_empty();
                if typing_name {
                    // Let the input emit PressEnter, which saves the current layout.
                    return;
                }
                cx.stop_propagation();
                self.switch_selected(window, cx);
            }
            _ => {}
        }
    }
}

impl Render for WorkspacesModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, fg, primary, danger, hover) = (
            theme.border,
            theme.muted_foreground,
            theme.foreground,
            theme.primary,
            theme.danger,
            theme.list_hover,
        );
        let mut list = v_flex()
            .id("workspaces-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_1p5()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(border);
        if self.list.is_empty() {
            list = list.child(
                div()
                    .p_2()
                    .text_sm()
                    .text_color(muted)
                    .child(tr("Сохранённых рабочих пространств пока нет")),
            );
        } else {
            for (ix, ws) in self.list.iter().enumerate() {
                let selected = self.selected == Some(ix);
                let name = ws.name.clone();
                let tabs = ws.tab_count();
                let dual = ws.has_dual_panes();
                list = list.child(
                    h_flex()
                        .id(("ws-row", ix))
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded_md()
                        .cursor_pointer()
                        .when(selected, |d| d.bg(hover))
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, window, cx| this.switch_to(ix, window, cx)))
                        .child(Icon::new(Lucide::LayoutGrid).size_4().text_color(primary))
                        .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(FontWeight::MEDIUM).text_color(fg).child(name))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(muted)
                                .child(trf("Вкладок: {}", &[&tabs])),
                        )
                        .when(dual, |d| {
                            d.child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_1()
                                    .items_center()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(Icon::new(Lucide::Columns2).size_3p5())
                                    .child(tr("Две панели")),
                            )
                        })
                        .child(
                            Button::new(("ws-del", ix))
                                .ghost()
                                .xsmall()
                                .icon(Lucide::Trash)
                                .named_tooltip(tr("Удалить"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.delete_at(ix, cx);
                                })),
                        ),
                );
            }
        }
        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .capture_key_down(cx.listener(Self::on_key))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.input)))
                    .child(
                        Button::new("ws-save")
                            .primary()
                            .small()
                            .label(tr("Сохранить текущее"))
                            .on_click(cx.listener(|this, _, window, cx| this.save_current(window, cx))),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr(
                        "Введите название и нажмите «Сохранить текущее». Щелчок по строке или Enter — переключиться.",
                    )),
            )
            .when_some(self.error.clone(), |d, err| {
                d.child(div().text_xs().text_color(danger).child(err))
            })
            .child(list)
    }
}

#[derive(Clone)]
struct JumpRow {
    path: PathBuf,
    is_file: bool,
    score: Option<f32>,
    kind: String,
    snippet: String,
    location: String,
}

/// The body of the tab search dialog: filters open and closed tabs as the
/// query changes and opens the first match on Enter.
struct TabSearchView {
    input: Entity<InputState>,
    open_items: Vec<(usize, String, String, bool)>,
    closed_items: Vec<(usize, String, String)>,
    workspace: WeakEntity<Workspace>,
    accepted: bool,
    _subs: Vec<Subscription>,
}

impl TabSearchView {
    fn new(
        open_items: Vec<(usize, String, String, bool)>,
        closed_items: Vec<(usize, String, String)>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Поиск по открытым и закрытым вкладкам…")));
        let subs = vec![cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => {
                this.accept_top(window, cx);
            }
            _ => {}
        })];
        Self { input, open_items, closed_items, workspace, accepted: false, _subs: subs }
    }

    fn accept_top(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.accepted {
            return false;
        }
        let needle = self.input.read(cx).value().trim().to_lowercase();
        let matches = |title: &str, path: &str| {
            needle.is_empty() || title.to_lowercase().contains(&needle) || path.to_lowercase().contains(&needle)
        };
        let open = self.open_items.iter().find(|(_, title, path, _)| matches(title, path)).map(|(ix, ..)| *ix);
        if let Some(ix) = open {
            self.accepted = true;
            let ws = self.workspace.clone();
            let _ = ws.update(cx, |this, cx| {
                this.settings_view = None;
                this.activate(ix, window, cx);
            });
            window.close_dialog(cx);
            return true;
        }
        let closed = self.closed_items.iter().find(|(_, title, path)| matches(title, path)).map(|(ix, ..)| *ix);
        if let Some(ix) = closed {
            self.accepted = true;
            let ws = self.workspace.clone();
            let _ = ws.update(cx, |this, cx| {
                if ix < this.closed_tabs.len() {
                    let spec = this.closed_tabs.remove(ix);
                    this.open_spec(spec, window, cx);
                }
            });
            window.close_dialog(cx);
            return true;
        }
        false
    }
}

impl Render for TabSearchView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let needle = self.input.read(cx).value().trim().to_lowercase();
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let hover = theme.list_hover;
        let primary = theme.primary;
        let border = theme.border;
        let matches = |title: &str, path: &str| {
            needle.is_empty() || title.to_lowercase().contains(&needle) || path.to_lowercase().contains(&needle)
        };
        let mut list = v_flex().id("tab-search-list").gap_1().max_h(crate::ui::s(380.)).overflow_y_scroll();
        for (ix, title, path, pinned) in &self.open_items {
            if !matches(title, path) {
                continue;
            }
            let ws_pick = self.workspace.clone();
            let ix = *ix;
            let pinned = *pinned;
            list = list.child(
                h_flex()
                    .id(("tab-search-open", ix))
                    .px_2()
                    .py_1p5()
                    .gap_2()
                    .rounded_md()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(move |_, window, cx| {
                        let _ = ws_pick.update(cx, |this, cx| {
                            this.settings_view = None;
                            this.activate(ix, window, cx);
                        });
                        window.close_dialog(cx);
                    })
                    .child(
                        Icon::new(if pinned { Lucide::Pin } else { Lucide::Folder })
                            .size_3p5()
                            .text_color(if pinned { primary } else { muted }),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(fg).truncate().child(title.clone()))
                            .child(div().text_xs().text_color(muted).truncate().child(path.clone())),
                    ),
            );
        }
        if !self.closed_items.is_empty() {
            let any_closed = self.closed_items.iter().any(|(_, t, p)| matches(t, p));
            if any_closed {
                list = list.child(
                    div()
                        .pt_2()
                        .mt_1()
                        .border_t_1()
                        .border_color(border)
                        .text_xs()
                        .text_color(muted)
                        .child(tr("Недавно закрытые")),
                );
                for (ix, title, path) in &self.closed_items {
                    if !matches(title, path) {
                        continue;
                    }
                    let ws_pick = self.workspace.clone();
                    let ix = *ix;
                    list = list.child(
                        h_flex()
                            .id(("tab-search-closed", ix))
                            .px_2()
                            .py_1p5()
                            .gap_2()
                            .rounded_md()
                            .items_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(move |_, window, cx| {
                                let _ = ws_pick.update(cx, |this, cx| {
                                    if ix < this.closed_tabs.len() {
                                        let spec = this.closed_tabs.remove(ix);
                                        this.open_spec(spec, window, cx);
                                    }
                                });
                                window.close_dialog(cx);
                            })
                            .child(Icon::new(Lucide::Clock).size_3p5().text_color(muted))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_xs().text_color(fg).truncate().child(title.clone()))
                                    .child(div().text_xs().text_color(muted).truncate().child(path.clone())),
                            ),
                    );
                }
            }
        }
        v_flex().gap_2().child(Input::new(&self.input)).child(list)
    }
}

/// Ctrl+P: universal fuzzy jump to known folders AND indexed files, plus optional
/// semantic search when a `Capability::Search` plugin is active. Ctrl+Enter opens in split.
pub struct QuickJump {
    input: Entity<InputState>,
    items: Vec<PathBuf>,
    root: PathBuf,
    file_results: Vec<PathBuf>,
    has_semantic: bool,
    semantic_mode: bool,
    semantic_loading: bool,
    semantic_searched: bool,
    semantic_error: String,
    semantic_results: Vec<folderfox_plugin::SearchHit>,
    _search_task: Option<Task<()>>,
    selected: usize,
    scroll: ScrollHandle,
    workspace: WeakEntity<Workspace>,
    _subs: Vec<Subscription>,
}

impl QuickJump {
    fn new(items: Vec<PathBuf>, root: PathBuf, workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Папка или файл: часть пути или имени")));
        let has_semantic = crate::plugins::search_plugin_id().is_some();
        let subs = vec![cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.selected = 0;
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
            has_semantic,
            semantic_mode: false,
            semantic_loading: false,
            semantic_searched: false,
            semantic_error: String::new(),
            semantic_results: Vec::new(),
            _search_task: None,
            selected: 0,
            scroll: ScrollHandle::new(),
            workspace,
            _subs: subs,
        }
    }

    fn set_semantic_mode(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_semantic || self.semantic_mode == on {
            return;
        }
        self.semantic_mode = on;
        self.selected = 0;
        self.scroll.scroll_to_item(0);
        self.semantic_error.clear();
        self.semantic_searched = false;
        let placeholder = if on {
            tr("Поиск по смыслу: опишите содержимое файла")
        } else {
            tr("Папка или файл: часть пути или имени")
        };
        self.input.update(cx, |inp, cx| inp.set_placeholder(placeholder, window, cx));
        self.schedule_search(cx);
        cx.notify();
    }

    fn schedule_search(&mut self, cx: &mut Context<Self>) {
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
        if self.semantic_mode {
            self.semantic_loading = true;
            self.semantic_searched = false;
            self.semantic_error.clear();
            self._search_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(220)).await;
                let (tx, rx) = futures::channel::oneshot::channel();
                std::thread::spawn(move || {
                    let res = crate::plugins::search(&query, None, 25, std::time::Duration::from_secs(20));
                    let _ = tx.send(res);
                });
                if let Ok(res) = rx.await {
                    let _ = this.update(cx, |this, cx| {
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
            let reply = crate::everything::search(query, root, engine);
            if let Ok(Ok(entries)) = reply.await {
                let files: Vec<PathBuf> = entries
                    .into_iter()
                    .filter(|e| !e.is_dir)
                    .take(25)
                    .filter_map(|e| e.full().cloned())
                    .collect();
                let _ = this.update(cx, |this, cx| {
                    this.file_results = files;
                    cx.notify();
                });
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
        if self.semantic_mode {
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

    fn accept(&mut self, in_split: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Avoid jumping to a stale semantic result while a new query is in flight.
        if self.semantic_mode && self.semantic_loading {
            return;
        }
        let (rows, _) = self.rows(cx);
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
        let (active, muted, primary, danger) = (theme.list_active, theme.muted_foreground, theme.primary, theme.danger);
        let _ = window;
        let mut list_children: Vec<AnyElement> = Vec::with_capacity(rows.len() + 2);
        if self.semantic_mode {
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
        for (i, row) in rows.into_iter().enumerate() {
            if !self.semantic_mode && i == folder_count && row.is_file {
                list_children.push(
                    div()
                        .px_2()
                        .pt_2()
                        .text_size(crate::ui::s(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .child(tr("Файлы"))
                        .into_any_element(),
                );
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
            let loc = row.location;
            let snippet = row.snippet;
            let item = v_flex()
                .id(("jump", i))
                .px_2()
                .py_1()
                .gap_0p5()
                .rounded_md()
                .cursor_pointer()
                .when(i == self.selected, |d| d.bg(active))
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
                        .child(div().text_xs().text_color(muted).truncate().child(full)),
                )
                .when(!snippet.is_empty(), |d| {
                    d.child(div().pl_5().text_xs().text_color(muted).truncate().child(snippet))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.selected = i;
                    this.accept(window.modifiers().control, window, cx);
                }));
            list_children.push(item.into_any_element());
        }
        let semantic_mode = self.semantic_mode;
        let has_semantic = self.has_semantic;
        v_flex()
            .gap_2()
            .key_context("QuickJump")
            .on_action(cx.listener(|this, _: &QuickJumpToggleMode, window, cx| {
                if this.has_semantic {
                    this.set_semantic_mode(!this.semantic_mode, window, cx);
                }
            }))
            .capture_key_down(cx.listener(move |this, ev: &KeyDownEvent, _window, cx| match ev.keystroke.key.as_str() {
                "down" => {
                    this.selected = (this.selected + 1).min(count.saturating_sub(1));
                    this.scroll.scroll_to_item(this.selected);
                    cx.notify();
                }
                "up" => {
                    this.selected = this.selected.saturating_sub(1);
                    this.scroll.scroll_to_item(this.selected);
                    cx.notify();
                }
                _ => {}
            }))
            .when(has_semantic, |d| {
                d.child(
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new("jump-mode-std")
                                .xsmall()
                                .when(!semantic_mode, |b| b.primary())
                                .when(semantic_mode, |b| b.ghost())
                                .label(tr("Файлы и папки"))
                                .on_click(cx.listener(|this, _, window, cx| this.set_semantic_mode(false, window, cx))),
                        )
                        .child(
                            Button::new("jump-mode-sem")
                                .xsmall()
                                .when(semantic_mode, |b| b.primary())
                                .when(!semantic_mode, |b| b.ghost())
                                .icon(Lucide::Search)
                                .label(tr("По смыслу"))
                                .on_click(cx.listener(|this, _, window, cx| this.set_semantic_mode(true, window, cx))),
                        )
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
                    .child(div().flex_1().min_w_0().child(Input::new(&self.input))),
            )
            .child(
                v_flex()
                    .id("jump-list")
                    .max_h(crate::ui::s(380.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(list_children),
            )
            .child(div().text_xs().text_color(muted).child(if has_semantic {
                tr("↑↓ — выбор · Tab — по смыслу · Enter — перейти · Ctrl+Enter — в сплит")
            } else {
                tr("↑↓ — выбор · Enter — перейти · Ctrl+Enter — в сплит")
            }))
    }
}

/// A path from the saved session, kept exactly as saved. Virtual tabs have no
/// filesystem folder to probe and must never fall back to Home; network/UNC
/// paths would block the UI thread. The pane's async loader reports a missing
/// local folder.
fn restore_session_path(p: PathBuf) -> PathBuf {
    // No filesystem probe here: virtual URIs have no folder to check, and
    // probing network/UNC paths blocks the UI thread. The pane loader reports
    // missing folders once the tab opens.
    p
}

/// Paths that are places rather than local filesystem entries and can be
/// resolved without touching the disk.
fn is_virtual_path(p: &Path) -> bool {
    fs::is_home(p)
        || fs::is_shell_path(p)
        || crate::gvfs::is_uri(p)
        || crate::cloud_vfs::is_cloud(p)
        || crate::trash::is_trash(p)
        || crate::disk_usage::is_page(p)
        || crate::downloads_ui::is_page(p)
        || crate::recent_files::is_recent(p)
}

fn resolve_virtual_target(p: &Path) -> Option<TabSpec> {
    is_virtual_path(p).then(|| TabSpec::folder(p.to_path_buf()))
}

/// Resolves a local folder (or a file's folder with the cursor on it).
/// Blocking filesystem checks: call it off the UI thread.
fn resolve_local_target(p: &Path) -> Option<TabSpec> {
    if p.is_dir() {
        return Some(TabSpec::folder(p.to_path_buf()));
    }
    if p.is_file() {
        let parent = p.parent()?.to_path_buf();
        return Some(TabSpec { left: parent, select: Some(fs::display_name(p)), ..TabSpec::default() });
    }
    None
}

/// Splits paths into virtual targets that can open immediately and local
/// paths that have to be checked on a background thread.
fn split_targets(paths: Vec<PathBuf>) -> (Vec<TabSpec>, Vec<PathBuf>) {
    let mut ready = Vec::new();
    let mut local = Vec::new();
    for p in paths {
        match resolve_virtual_target(&p) {
            Some(spec) => ready.push(spec),
            None => local.push(p),
        }
    }
    (ready, local)
}

/// Folder (or the folder of a file, with the cursor on it) to open for `p`.
fn resolve_target(p: &Path) -> Option<TabSpec> {
    resolve_virtual_target(p).or_else(|| resolve_local_target(p))
}

/// First-run window size: about 70% of the primary display (logical px),
/// at least 900x600 and never larger than the display.
pub fn window_size_for(display: Size<Pixels>) -> Size<Pixels> {
    let (dw, dh) = (f32::from(display.width), f32::from(display.height));
    let w = (dw * 0.7).max(900.).min(dw.max(1.));
    let h = (dh * 0.7).max(600.).min(dh.max(1.));
    size(px(w.round()), px(h.round()))
}

fn default_window_size(cx: &App) -> Size<Pixels> {
    match cx.primary_display() {
        Some(d) => window_size_for(d.bounds().size),
        None => size(px(1200.), px(760.)),
    }
}

/// Saved bounds that no longer fit (smaller or moved display): shrink to the
/// display they mostly sit on, or centre on the primary one when none does.
pub fn fit_rect(saved: Bounds<Pixels>, displays: &[Bounds<Pixels>]) -> Bounds<Pixels> {
    let Some(first) = displays.first() else { return saved };
    let c = saved.center();
    let target = displays.iter().find(|d| d.contains(&c)).copied();
    let on = target.unwrap_or(*first);
    let w = saved.size.width.min(on.size.width);
    let h = saved.size.height.min(on.size.height);
    let (mut x, mut y) = (saved.origin.x, saved.origin.y);
    if target.is_none() {
        x = on.origin.x + (on.size.width - w) / 2.;
        y = on.origin.y + (on.size.height - h) / 2.;
    }
    x = x.max(on.origin.x).min(on.origin.x + on.size.width - w);
    y = y.max(on.origin.y).min(on.origin.y + on.size.height - h);
    Bounds::new(point(x, y), size(w, h))
}

fn fit_to_displays(saved: Bounds<Pixels>, cx: &App) -> Bounds<Pixels> {
    let mut displays: Vec<Bounds<Pixels>> = cx.displays().iter().map(|d| d.bounds()).collect();
    if let Some(p) = cx.primary_display() {
        let pb = p.bounds();
        displays.retain(|b| *b != pb);
        displays.insert(0, pb);
    }
    fit_rect(saved, &displays)
}

fn window_options(cx: &App) -> WindowOptions {
    // Later windows are shifted so they do not cover the first exactly.
    let n = cx.windows().len().min(8) as f32;
    let mut wb = None;
    if cx.windows().is_empty()
        && let Some(saved) = session::load()
        && let Some([x, y, w, h]) = saved.window_bounds
        && x.is_finite()
        && y.is_finite()
        && (400.0..=16000.0).contains(&w)
        && (300.0..=16000.0).contains(&h)
    {
        let bounds = fit_to_displays(Bounds::new(point(px(x), px(y)), size(px(w), px(h))), cx);
        wb = Some(if saved.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        });
    }
    let window_bounds = wb.unwrap_or_else(|| {
        let mut bounds = Bounds::centered(None, default_window_size(cx), cx);
        bounds.origin.x += px(28. * n);
        bounds.origin.y += px(28. * n);
        WindowBounds::Windowed(bounds)
    });
    WindowOptions {
        window_bounds: Some(window_bounds),
        window_min_size: Some(size(px(640.), px(420.))),
        window_background: crate::glass::behind(cx),
        // Matches folderfox.desktop, so Linux docks show the icon.
        app_id: Some("folderfox".into()),
        // The workspace draws its own title bar with the tabs in it.
        titlebar: Some(TitlebarOptions {
            title: Some(concat!("FolderFox ", env!("CARGO_PKG_VERSION")).into()),
            ..gpui_kit::component::TitleBar::title_bar_options()
        }),
        // Linux: no server frame on top of ours.
        #[cfg(target_os = "linux")]
        window_decorations: Some(WindowDecorations::Client),
        ..gpui_kit::component::TitleBar::window_options()
    }
}

/// Windows asked for but not on the screen yet: the system opens them later.
static OPENING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// No window is open and none is on its way.
pub fn no_windows(cx: &App) -> bool {
    OPENING.load(std::sync::atomic::Ordering::Relaxed) == 0 && cx.windows().is_empty()
}

/// The first window: restores the session.
pub fn open_main_window(cx: &mut App) {
    open_workspace(None, cx);
}

/// Another window with one tab per path (no session restore or saving).
pub fn open_window(paths: Vec<PathBuf>, cx: &mut App) {
    open_window_tabs(paths.into_iter().map(TabSpec::folder).collect(), cx);
}

fn open_window_tabs(tabs: Vec<TabSpec>, cx: &mut App) {
    open_workspace(Some(tabs), cx);
}

fn open_workspace(tabs: Option<Vec<TabSpec>>, cx: &mut App) {
    use std::sync::atomic::Ordering::Relaxed;
    crate::cancel_quit_wait();
    let options = window_options(cx);
    OPENING.fetch_add(1, Relaxed);
    let opened = gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| Workspace::build(tabs, window, cx)));
    cx.spawn(async move |cx| {
        let result = opened.await;
        OPENING.fetch_sub(1, Relaxed);
        match result {
            Ok(_) => crate::updater::confirm_startup_ok(),
            Err(e) => {
                eprintln!("folderfox: cannot open the window: {e}");
                crate::report::note(format!("cannot open the window: {e}"));
                cx.update(|cx| {
                    if no_windows(cx)
                        && !(crate::settings::General::get(cx).keep_in_tray && crate::tray_icon_started())
                    {
                        cx.quit();
                    }
                });
            }
        }
    })
    .detach();
}

/// Opens resolved request targets, or brings the window forward when a plain
/// second launch handed over nothing usable.
fn present_request_specs(specs: Vec<TabSpec>, in_window: bool, cx: &mut App) {
    crate::cancel_quit_wait();
    let main = Mains::latest(cx);
    if specs.is_empty() {
        // A plain second launch just brings the window forward.
        match main {
            Some((handle, _)) => {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
            None => {
                open_window_tabs(Vec::new(), cx);
            }
        }
        return;
    }
    if !in_window && let Some((handle, ws)) = main {
        let tabs = specs.clone();
        let done = handle
            .update(cx, move |_, window, cx| {
                let _ = ws.update(cx, |ws, cx| {
                    for spec in tabs {
                        ws.open_spec(spec, window, cx);
                    }
                });
                window.activate_window();
            })
            .is_ok();
        if done {
            return;
        }
    }
    open_window_tabs(specs, cx);
}

/// Applies the folders another launch handed over, as the setting says.
fn handle_request(req: crate::instance::Request, cx: &mut App) {
    if let Some(id) = &req.plugin {
        // A link from the browser must not pull the window over the page.
        crate::plugins::wake(id);
        return;
    }
    let in_window = req.new_window || crate::settings::General::get(cx).folder_target == "window";
    let (ready, local) = split_targets(req.paths);
    let had_ready = !ready.is_empty();
    if had_ready {
        present_request_specs(ready, in_window, cx);
    }
    if local.is_empty() {
        if !had_ready {
            present_request_specs(Vec::new(), in_window, cx);
        }
        return;
    }
    cx.spawn(async move |cx| {
        let specs = cx
            .background_spawn(async move { local.iter().filter_map(|p| resolve_local_target(p)).collect::<Vec<_>>() })
            .await;
        cx.update(|cx| {
            if !had_ready || !specs.is_empty() {
                present_request_specs(specs, in_window, cx);
            }
        });
    })
    .detach();
}

/// Handles requests from other launches on the UI thread.
pub fn serve_requests(mut rx: futures::channel::mpsc::UnboundedReceiver<crate::instance::Request>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Some(req) = rx.next().await {
            // The window the folders belong in may still be opening.
            for _ in 0..100 {
                if OPENING.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                    break;
                }
                cx.background_executor().timer(std::time::Duration::from_millis(30)).await;
            }
            cx.update(|cx| handle_request(req, cx));
        }
    })
    .detach();
}

/// The window used last.
pub fn latest_window(cx: &mut App) -> Option<AnyWindowHandle> {
    Mains::latest(cx).map(|(handle, _)| handle)
}

/// Shows a folder as another program would ask for it.
pub fn show_folder(dir: &Path, cx: &mut App) {
    handle_request(crate::instance::Request { paths: vec![dir.to_path_buf()], ..Default::default() }, cx);
}

/// Shows the messages of the plugins in the window used last.
pub fn serve_plugins(cx: &mut App) {
    let mut rx = crate::plugins::events();
    cx.spawn(async move |cx| {
        while let Some(event) = rx.next().await {
            cx.update(|cx| {
                let Some((handle, ws)) = Mains::latest(cx) else { return };
                let _ = handle.update(cx, |_, window, cx| match event {
                    crate::plugins::Event::Say(name, text) => window.push_notification(format!("{name}: {text}"), cx),
                    crate::plugins::Event::Open(dir) => {
                        let _ = ws.update(cx, |ws, cx| ws.open_tab(dir, window, cx));
                    }
                });
            });
        }
    })
    .detach();
}

/// Handles local JSON API calls (from CLI `--api` and Windows `WM_COPYDATA`) on the UI thread.
pub fn serve_api(mut rx: futures::channel::mpsc::UnboundedReceiver<crate::instance::ApiCall>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Some((raw, reply_tx)) = rx.next().await {
            let reply = cx.update(|cx| crate::api::handle_json(&raw, cx));
            let _ = reply_tx.send(reply);
        }
    })
    .detach();
}

/// Returns a JSON snapshot of open FolderFox windows, tabs, active paths, and selection.
pub fn api_state(cx: &mut App) -> serde_json::Value {
    let mains = cx.default_global::<Mains>().0.clone();
    let mut windows = Vec::new();
    for (_, weak_ws) in mains {
        let Some(ws_ent) = weak_ws.upgrade() else { continue };
        let ws = ws_ent.read(cx);
        let active_ix = ws.active;
        let tabs: Vec<serde_json::Value> = ws
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let p = t.active().read(cx);
                serde_json::json!({
                    "index": i,
                    "active": i == active_ix,
                    "path": p.path.to_string_lossy(),
                    "title": p.title(),
                    "dual": t.layout.is_split(),
                })
            })
            .collect();
        let active_pane = ws.pane().read(cx);
        let selected: Vec<String> = active_pane
            .selected_paths()
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        windows.push(serde_json::json!({
            "active_tab": active_ix,
            "active_path": active_pane.path.to_string_lossy(),
            "selected": selected,
            "tabs": tabs,
        }));
    }
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "windows": windows,
    })
}

fn apply_api_open(spec: TabSpec, new_tab: bool, cx: &mut App) {
    crate::cancel_quit_wait();
    if let Some((handle, ws)) = Mains::latest(cx) {
        let _ = handle.update(cx, move |_, window, cx| {
            let _ = ws.update(cx, |ws, cx| {
                if new_tab {
                    ws.open_spec(spec, window, cx);
                } else {
                    ws.settings_view = None;
                    let pane = ws.pane().clone();
                    pane.update(cx, |p, cx| {
                        p.navigate(spec.left.clone(), window, cx);
                        if let Some(sel) = spec.select.clone() {
                            p.select_name(sel);
                        }
                    });
                }
            });
            window.activate_window();
        });
        cx.activate(true);
    } else {
        open_window_tabs(vec![spec], cx);
        cx.activate(true);
    }
}

/// Navigates the active window (or opens a new tab/window) to `path` via the JSON API.
pub fn api_open(path: PathBuf, new_tab: bool, select: Option<String>, cx: &mut App) {
    if select.is_none() {
        if let Some(spec) = resolve_virtual_target(&path) {
            apply_api_open(spec, new_tab, cx);
            return;
        }
    } else if is_virtual_path(&path) {
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_else(|| path.clone());
        apply_api_open(TabSpec { left: dir, select, ..TabSpec::default() }, new_tab, cx);
        return;
    }
    let path = path;
    cx.spawn(async move |cx| {
        let spec = cx
            .background_spawn(async move {
                if let Some(sel) = select {
                    let dir = if path.is_dir() { path } else { path.parent().map(Path::to_path_buf).unwrap_or(path) };
                    TabSpec { left: dir, select: Some(sel), ..TabSpec::default() }
                } else if let Some(resolved) = resolve_target(&path) {
                    resolved
                } else {
                    TabSpec::folder(path)
                }
            })
            .await;
        cx.update(|cx| apply_api_open(spec, new_tab, cx));
    })
    .detach();
}

/// Executes a whitelisted non-destructive command by its keymap ID on the active FolderFox window.
pub fn api_run_command(id: &str, cx: &mut App) -> Result<(), String> {
    let def = crate::keymap::actions()
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| format!("unknown command '{id}'"))?;
    let Some((handle, ws)) = Mains::latest(cx) else {
        return Err("no active FolderFox window".into());
    };
    let action = (def.make)();
    handle
        .update(cx, move |_, window, cx| {
            let _ = ws.update(cx, |ws, cx| {
                let focus = ws.pane().read(cx).focus_handle();
                window.focus(&focus, cx);
            });
            window.dispatch_action(action, cx);
        })
        .map_err(|e| e.to_string())
}

fn start_path() -> PathBuf {
    #[cfg(feature = "dev")]
    if let Some(p) = crate::devdata::start_dir() {
        return p;
    }
    crate::instance::arg_path()
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from(fs::HOME))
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

/// Custom tab title from the dialog field: whitespace-only means the
/// automatic title (no custom title).
fn tab_custom_title(raw: &str) -> Option<String> {
    let val = raw.trim();
    (!val.is_empty()).then(|| val.to_string())
}

/// Whether typed address-bar text is a URI (scheme `://` or a virtual page),
/// whose `%` characters must stay as typed rather than be expanded as variables.
fn is_uri_input(text: &str) -> bool {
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

#[cfg(test)]
mod env_expansion_tests {
    use super::{expand_env_vars, is_uri_input};
    use core::prelude::v1::test;

    #[test]
    fn tab_custom_title_trims_and_clears_blank() {
        assert_eq!(super::tab_custom_title("  Work  "), Some("Work".to_string()));
        assert_eq!(super::tab_custom_title("   \t"), None);
        assert_eq!(super::tab_custom_title(""), None);
    }

    #[test]
    fn expands_known_vars_and_keeps_unknown_and_malformed() {
        let name = format!("FOLDERFOX_ENV_TEST_{}", std::process::id());
        let empty = format!("FOLDERFOX_ENV_EMPTY_{}", std::process::id());
        unsafe {
            std::env::set_var(&name, "/tmp/expanded");
            std::env::set_var(&empty, "");
        }
        assert_eq!(expand_env_vars(&format!("%{name}%/file")), "/tmp/expanded/file");
        assert_eq!(expand_env_vars(&format!("%{name}%\\file")), "/tmp/expanded\\file");
        assert_eq!(
            expand_env_vars(&format!("%{name}%/%NOPE_FF%")),
            "/tmp/expanded/%NOPE_FF%"
        );
        assert_eq!(expand_env_vars("%FOLDERFOX_SURELY_MISSING_XYZ%\\a"), "%FOLDERFOX_SURELY_MISSING_XYZ%\\a");
        // Malformed references never panic and stay as typed.
        assert_eq!(expand_env_vars("100% unclosed"), "100% unclosed");
        assert_eq!(expand_env_vars("trail %"), "trail %");
        assert_eq!(expand_env_vars("a %% b"), "a %% b");
        assert_eq!(expand_env_vars("%%"), "%%");
        assert_eq!(expand_env_vars("%%PATH%%"), "%%PATH%%");
        assert_eq!(expand_env_vars("%UNKNOWN"), "%UNKNOWN");
        assert_eq!(expand_env_vars(""), "");
        assert_eq!(expand_env_vars("plain/path"), "plain/path");
        // An empty value disappears; an empty name stays as typed.
        assert_eq!(expand_env_vars(&format!("a%{empty}%b")), "ab");
        // Case-insensitive lookup on Windows.
        #[cfg(windows)]
        assert_eq!(
            expand_env_vars(&format!("%{lower}%/file", lower = name.to_ascii_lowercase())),
            "/tmp/expanded/file"
        );
        #[cfg(unix)]
        assert_eq!(
            expand_env_vars(&format!("%{lower}%/file", lower = name.to_ascii_lowercase())),
            format!("%{}%/file", name.to_ascii_lowercase()),
            "Unix environment names are case-sensitive"
        );
        unsafe {
            std::env::remove_var(&name);
            std::env::remove_var(&empty);
        }
    }

    #[test]
    fn uris_are_recognized_so_percent_stays_typed() {
        for uri in [
            "cloud://nas/%TEMP%",
            "trash:///",
            "disk:///",
            "downloads:///",
            "recent:///",
            "folderfox:home",
            "sftp://user:p%ss@host/%PATH%",
        ] {
            assert!(is_uri_input(uri), "{uri}");
        }
        for local in [r"C:\%USERPROFILE%\x", "/tmp/%HOME%", r"\\server\share\%TEMP%", "~/a/%X%"] {
            assert!(!is_uri_input(local), "{local}");
        }
    }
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

/// The UI scale choice: a manual factor, or automatic from the display.
#[derive(Clone, Copy)]
pub struct ScaleMode {
    pub manual: Option<f32>,
    /// What auto would give for the display the window is on now.
    pub auto: f32,
}
impl Global for ScaleMode {}

impl ScaleMode {
    pub fn effective(&self) -> f32 {
        self.manual.unwrap_or(self.auto)
    }
}

pub fn scale_mode(cx: &App) -> ScaleMode {
    cx.try_global::<ScaleMode>().copied().unwrap_or(ScaleMode { manual: None, auto: 1. })
}

pub fn set_scale_mode(mode: ScaleMode, cx: &mut App) {
    cx.set_global(mode);
    apply_ui_scale(mode.effective(), cx);
}

/// Scales fonts (and with them everything sized in rems) and our own
/// pixel sizes (`ui::s`); `UiScale` tells observers the value changed.
pub fn apply_ui_scale(scale: f32, cx: &mut App) {
    crate::ui::set_scale(scale);
    if (crate::pane::ui_scale(cx) - scale).abs() > 0.0001 {
        cx.set_global(crate::pane::UiScale(scale));
    }
    let theme = gpui_kit::component::Theme::global_mut(cx);
    theme.font_size = px(16. * scale);
    theme.mono_font_size = px(13. * scale);
}

fn places() -> Vec<Place> {
    let home = Some(PathBuf::from(fs::HOME));
    let candidates = [
        (tr("Главная"), home, Lucide::LayoutDashboard),
        (tr("Домашняя"), dirs::home_dir(), Lucide::User),
        (tr("Рабочий стол"), dirs::desktop_dir(), Lucide::Monitor),
        (tr("Загрузки"), dirs::download_dir(), Lucide::Download),
        (tr("Документы"), dirs::document_dir(), Lucide::FileText),
        (tr("Изображения"), dirs::picture_dir(), Lucide::Image),
        (tr("Музыка"), dirs::audio_dir(), Lucide::Music),
        (tr("Видео"), dirs::video_dir(), Lucide::Video),
        (tr("Недавние"), cfg!(target_os = "linux").then(|| PathBuf::from(crate::recent_files::URI)), Lucide::Clock),
    ];
    candidates
        .into_iter()
        .filter_map(|(label, path, icon)| {
            path.filter(|p| p.is_dir() || fs::is_home(p) || crate::recent_files::is_recent(p)).map(|path| Place { label: label.into(), path, icon })
        })
        .collect()
}

#[cfg(test)]
mod scale_window_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn drag_starts_at_visible_size() {
        let w = 800. / 1.25;
        let left = visible_split(0.15, w);
        assert_eq!(left * w, PANE_MIN_W);
        let after = visible_split(left + 46. / 800., w);
        assert!(((after - left) * 800. - 46.).abs() < 0.001);
        assert_eq!(w - visible_split(0.85, w) * w - SPLITTER_W, PANE_MIN_W);
        assert_eq!(visible_split(0.5, 485.) * 485., 240.);
        assert_eq!(visible_split(0.5, 900.), 0.5);
        let h = visible_bottom_height(280., 332., false);
        assert_eq!(h, 189.);
        assert_eq!(visible_bottom_height(h - 45. / 1.25, 332., false), 153.);
        assert_eq!(visible_bottom_height(280., 332., true), 159.);
    }

    fn b(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn default_size_is_seventy_percent() {
        let s = window_size_for(size(px(2560.), px(1440.)));
        assert_eq!((f32::from(s.width), f32::from(s.height)), (1792., 1008.));
        let s = window_size_for(size(px(1280.), px(720.)));
        assert_eq!((f32::from(s.width), f32::from(s.height)), (900., 600.));
        let s = window_size_for(size(px(800.), px(500.)));
        assert_eq!((f32::from(s.width), f32::from(s.height)), (800., 500.));
    }

    #[test]
    fn saved_bounds_are_clamped() {
        let d = [b(0., 0., 1920., 1080.)];
        assert_eq!(fit_rect(b(100., 100., 800., 600.), &d), b(100., 100., 800., 600.));
        assert_eq!(fit_rect(b(0., 0., 3000., 2000.), &d), b(0., 0., 1920., 1080.));
        // Off-screen: centred on the display.
        assert_eq!(fit_rect(b(5000., 3000., 800., 600.), &d), b(560., 240., 800., 600.));
        // Partly off the right edge: pulled back.
        assert_eq!(fit_rect(b(1500., 100., 800., 600.), &d), b(1120., 100., 800., 600.));
    }

    #[test]
    fn compare_pane_entries_counts_unique_pairs_and_file_dir_collision() {
        use crate::pane::Mark;
        use std::time::{Duration, UNIX_EPOCH};
        let t0 = Some(UNIX_EPOCH + Duration::from_secs(1_000));
        let t1 = Some(UNIX_EPOCH + Duration::from_secs(1_010));
        let mk = |name: &str, is_dir: bool, size: u64, modified| CompareEntry {
            entry_key: name.to_string(),
            name: name.to_string(),
            is_dir,
            size,
            modified,
        };

        // Identical size+mtime and shared subfolder -> 0 top-level differences.
        let same = compare_pane_entries(
            &[mk("same.txt", false, 42, t0), mk("sub", true, 0, t0)],
            &[mk("same.txt", false, 42, t0), mk("sub", true, 0, t1)],
        );
        assert_eq!((same.only_left, same.only_right, same.differing_pairs), (0, 0, 0));
        assert!(same.left_marks.is_empty() && same.right_marks.is_empty());

        // 1 left-only, 1 right-only, 1 newer/older pair (counted ONCE, not twice!),
        // and 1 file-vs-dir collision (marked Differs on both sides, counted ONCE).
        let diff = compare_pane_entries(
            &[
                mk("only_l.txt", false, 1, t0),
                mk("shared.txt", false, 10, t1),
                mk("clash", false, 10, t0),
            ],
            &[
                mk("only_r.txt", false, 2, t0),
                mk("shared.txt", false, 10, t0),
                mk("clash", true, 0, t0),
            ],
        );
        assert_eq!(diff.only_left, 1);
        assert_eq!(diff.only_right, 1);
        assert_eq!(diff.differing_pairs, 2, "each conflicting pair must be counted once");
        assert_eq!(diff.left_marks.get("shared.txt"), Some(&Mark::Newer));
        assert_eq!(diff.right_marks.get("shared.txt"), Some(&Mark::Older));
        assert_eq!(diff.left_marks.get("clash"), Some(&Mark::Differs));
        assert_eq!(diff.right_marks.get("clash"), Some(&Mark::Differs));
    }

    #[test]
    fn region_cycle_and_compact_crumbs_behave_predictably() {
        assert_eq!(cycle_region_index(None, 4, true), Some(0));
        assert_eq!(cycle_region_index(None, 4, false), Some(3));
        assert_eq!(cycle_region_index(Some(3), 4, true), Some(0));
        assert_eq!(cycle_region_index(Some(0), 4, false), Some(3));
        assert_eq!(cycle_region_index(None, 0, true), None);

        let crumbs: Vec<(String, PathBuf)> = ["/", "home", "dev", "work", "folderfox", "src"]
            .into_iter()
            .enumerate()
            .map(|(i, s)| (s.to_string(), PathBuf::from(format!("/p{i}"))))
            .collect();
        let compact = compact_crumbs(&crumbs, 4);
        assert_eq!(compact.len(), 4);
        assert_eq!(compact[0].0, "/");
        assert_eq!(compact[1].0, "…");
        assert_eq!(compact[1].1, PathBuf::from("/p3"));
        assert_eq!(compact[2].0, "folderfox");
        assert_eq!(compact[3].0, "src");
    }

    #[test]
    fn restore_keeps_virtual_and_network_paths() {
        for p in [
            "cloud://nas/Documents",
            "smb://nas/media",
            "trash:///",
            "disk:///home/me",
            "downloads:///",
            "recent:///",
            "folderfox:home",
            r"\\server\share\folder",
            "/mnt/network/dir",
            "/definitely/missing/local/folder",
        ] {
            let path = PathBuf::from(p);
            assert_eq!(super::restore_session_path(path.clone()), path);
        }
    }

    #[test]
    fn virtual_targets_resolve_without_filesystem_checks() {
        for p in ["cloud://nas/Documents", "trash:///", "disk:///home/me", "downloads:///", "folderfox:home"] {
            let spec = super::resolve_virtual_target(Path::new(p)).expect(p);
            assert_eq!(spec.left, PathBuf::from(p));
        }
        assert!(super::resolve_virtual_target(Path::new("/definitely/missing/local/folder")).is_none());
        let (ready, local) = super::split_targets(vec![
            PathBuf::from("cloud://nas/Documents"),
            PathBuf::from("/tmp/some-local-folder"),
        ]);
        assert_eq!(ready.len(), 1);
        assert_eq!(local, vec![PathBuf::from("/tmp/some-local-folder")]);
    }
}

struct CompareEntry {
    entry_key: String,
    name: String,
    is_dir: bool,
    size: u64,
    modified: Option<std::time::SystemTime>,
}

struct ComparePanesResult {
    left_marks: HashMap<String, crate::pane::Mark>,
    right_marks: HashMap<String, crate::pane::Mark>,
    only_left: usize,
    only_right: usize,
    differing_pairs: usize,
}

fn compare_pane_entries(left: &[CompareEntry], right: &[CompareEntry]) -> ComparePanesResult {
    use crate::pane::Mark;
    let to_map = |list: &[CompareEntry]| -> HashMap<String, (bool, u64, Option<std::time::SystemTime>)> {
        list.iter()
            .map(|e| (crate::util::name_key(&e.name), (e.is_dir, e.size, e.modified)))
            .collect()
    };
    let (lmap, rmap) = (to_map(left), to_map(right));
    let mut only_left = 0usize;
    let mut only_right = 0usize;
    let mut differing_keys = std::collections::HashSet::new();

    let mut build_marks = |list: &[CompareEntry],
                           other: &HashMap<String, (bool, u64, Option<std::time::SystemTime>)>,
                           only_counter: &mut usize| {
        let mut out = HashMap::new();
        for e in list {
            let key = crate::util::name_key(&e.name);
            let mark = match other.get(&key) {
                None => {
                    *only_counter += 1;
                    Some(Mark::Only)
                }
                Some(&(other_dir, osize, omod)) => {
                    if e.is_dir && other_dir {
                        None
                    } else if e.is_dir != other_dir {
                        // File on one side, folder with the same name on the other.
                        differing_keys.insert(key);
                        Some(Mark::Differs)
                    } else {
                        // Two seconds of slack: FAT and network shares round times.
                        let newer = match (e.modified, omod) {
                            (Some(m), Some(o)) => m.duration_since(o).map(|d| d.as_secs() > 2).unwrap_or(false),
                            _ => false,
                        };
                        let older = match (e.modified, omod) {
                            (Some(m), Some(o)) => o.duration_since(m).map(|d| d.as_secs() > 2).unwrap_or(false),
                            _ => false,
                        };
                        let m = if newer {
                            Some(Mark::Newer)
                        } else if older {
                            Some(Mark::Older)
                        } else if e.size != osize {
                            Some(Mark::Differs)
                        } else {
                            None
                        };
                        if m.is_some() {
                            differing_keys.insert(key);
                        }
                        m
                    }
                }
            };
            if let Some(m) = mark {
                out.insert(e.entry_key.clone(), m);
            }
        }
        out
    };

    let left_marks = build_marks(left, &rmap, &mut only_left);
    let right_marks = build_marks(right, &lmap, &mut only_right);
    ComparePanesResult {
        left_marks,
        right_marks,
        only_left,
        only_right,
        differing_pairs: differing_keys.len(),
    }
}

/// Computes the next focus region index for `Ctrl+F6` / `Ctrl+Shift+F6`.
fn cycle_region_index(current: Option<usize>, len: usize, forward: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match current {
        None => {
            if forward {
                0
            } else {
                len - 1
            }
        }
        Some(i) => {
            if forward {
                (i + 1) % len
            } else {
                (i + len - 1) % len
            }
        }
    })
}

/// Collapses intermediate ancestor crumbs into `"…"` on narrow windows while
/// keeping root + parent + current folder visible.
fn compact_crumbs(crumbs: &[(String, PathBuf)], max_visible: usize) -> Vec<(String, PathBuf)> {
    if crumbs.len() <= max_visible || max_visible < 3 {
        return crumbs.to_vec();
    }
    let tail_len = max_visible - 2; // reserve 1 for root + 1 for "…"
    let tail_start = crumbs.len() - tail_len;
    let mut out = Vec::with_capacity(max_visible);
    out.push(crumbs[0].clone());
    // Clicking "…" navigates to the immediate hidden parent above the visible tail.
    let collapsed_target = crumbs[tail_start - 1].1.clone();
    out.push(("…".to_string(), collapsed_target));
    out.extend_from_slice(&crumbs[tail_start..]);
    out
}

#[derive(Clone, Copy, PartialEq)]
struct TabStripLayout {
    row: Pixels,
    tab: Pixels,
    overflow: bool,
    pills: bool,
}

/// Size a whole number of readable tabs beside the fixed window controls.
/// Keep Add (and Search when overflowing) outside the horizontal scroll area.
fn tab_strip_layout(viewport_w: Pixels, count: usize, pills: bool) -> TabStripLayout {
    let gap = if pills { crate::ui::s(4.) } else { px(1.) };
    let padding = crate::ui::s(8.);
    let min = crate::ui::s(132.);
    let room = (viewport_w - px(148.) - crate::ui::s(32.)).max(px(0.));
    let slots = |width: Pixels| ((width - padding + gap) / (min + gap)).floor() as usize;
    let overflow = count > slots(room);
    let row = if overflow { (room - crate::ui::s(28.)).max(px(0.)) } else { room };
    let visible = count.min(slots(row)).max(1);
    let per_tab = (row - padding - gap * (visible - 1) as f32) / visible as f32;
    let tab = per_tab.max(min).min(crate::ui::s(220.));
    TabStripLayout { row, tab, overflow, pills }
}

/// The title-bar colour behind browser-style tabs: a step darker than the
/// toolbar (`bg`) on dark themes, a touch darker on light ones.
fn chrome_bg(bg: Hsla) -> Hsla {
    let l = if bg.l < 0.5 { bg.l * 0.62 } else { (bg.l - 0.07).max(0.) };
    hsla(bg.h, bg.s, l, bg.a)
}

#[cfg(test)]
mod hop_tests {
    use super::*;
    use core::prelude::v1::test;
    use std::collections::HashSet;

    #[test]
    fn hop_codes_use_home_row_first_singles_while_short() {
        assert!(generate_hop_codes(0).is_empty());
        assert_eq!(
            generate_hop_codes(9),
            vec!["a", "s", "d", "f", "g", "h", "j", "k", "l"]
        );
        let all = generate_hop_codes(26);
        assert_eq!(all.len(), 26);
        assert!(all.iter().all(|code| code.len() == 1));
        assert_eq!(all.iter().collect::<HashSet<_>>().len(), 26);
    }

    #[test]
    fn hop_codes_are_prefix_free() {
        let codes = generate_hop_codes(36);
        assert_eq!(codes.len(), 36);
        assert!(codes.iter().all(|code| code.len() == 2));
        assert_eq!(codes[0], "aa");
        assert_eq!(codes[1], "as");
        assert_eq!(codes[2], "ad");
        // After all 26 second letters the first letter moves to the next home-row key.
        assert_eq!(codes[26], "sa");

        for count in [1, 5, 9, 10, 26, 27, 36, 60, 200, 676] {
            let codes = generate_hop_codes(count);
            assert_eq!(codes.len(), count);
            assert_eq!(codes.iter().collect::<HashSet<_>>().len(), count, "{count}");
            for i in 0..codes.len() {
                for j in 0..codes.len() {
                    if i != j {
                        assert!(
                            !codes[j].starts_with(&codes[i]),
                            "{count}: {:?} is a prefix of {:?}",
                            codes[i],
                            codes[j]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn hop_prefix_matching_narrows_and_executes_exact_hint() {
        let codes = generate_hop_codes(36);
        assert_eq!(hop_matches(&codes, "").len(), 36);
        assert_eq!(hop_matches(&codes, "a").len(), 26);
        assert_eq!(hop_matches(&codes, "s").len(), 10);
        assert_eq!(hop_matches(&codes, "aa"), vec![0]);
        assert!(hop_matches(&codes, "zz").is_empty());

        assert_eq!(hop_step(&codes, "", 'a'), HopStep::Narrow("a".into()));
        assert_eq!(hop_step(&codes, "a", 's'), HopStep::Execute(1));
        // After "s" only 10 hints exist in this 36-target set; "sz" is not one.
        assert_eq!(hop_step(&codes, "s", 'z'), HopStep::Ignore);
        assert_eq!(hop_step(&codes, "", 'z'), HopStep::Ignore);
        assert_eq!(hop_step(&codes, "", '1'), HopStep::Ignore);

        // Single-letter codes execute at once when the target list is short.
        let single = generate_hop_codes(9);
        assert_eq!(hop_step(&single, "", 'f'), HopStep::Execute(3));
        assert_eq!(hop_step(&single, "", 'x'), HopStep::Ignore);
    }
}

#[cfg(test)]
mod tab_strip_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn tab_strip_shrinks_tabs_and_preserves_window_controls() {
        let wide = tab_strip_layout(px(1200.), 2, false);
        assert!(!wide.overflow);
        assert_eq!(wide.tab, crate::ui::s(220.));
        for pills in [false, true] {
            for (width, count) in [(640., 6), (420., 20), (1120., 15)] {
                let layout = tab_strip_layout(px(width), count, pills);
                assert!(layout.overflow);
                assert!(layout.row + crate::ui::s(60.) <= px(width - 148.));
                assert!(layout.tab >= crate::ui::s(132.));
                assert!(layout.tab <= crate::ui::s(220.));
            }
        }
    }

    #[test]
    fn clipboard_paths_are_parsed_and_detected_as_full_paths() {
        // Unix absolute paths, surrounding whitespace and quotes.
        assert_eq!(parse_clipboard_path("  /tmp/a b  "), Some(PathBuf::from("/tmp/a b")));
        assert_eq!(parse_clipboard_path("\"/home/user/My Docs\""), Some(PathBuf::from("/home/user/My Docs")));
        assert_eq!(parse_clipboard_path("\r\n'/tmp/x'\n"), Some(PathBuf::from("/tmp/x")));
        assert_eq!(parse_clipboard_path("/"), Some(PathBuf::from("/")));

        // file:// URIs, including percent escapes and localhost.
        assert_eq!(parse_clipboard_path("file:///tmp/a%20b"), Some(PathBuf::from("/tmp/a b")));
        assert_eq!(parse_clipboard_path("FILE:///tmp/%D1%84"), Some(PathBuf::from("/tmp/ф")));
        assert_eq!(parse_clipboard_path("file://localhost/tmp/x"), Some(PathBuf::from("/tmp/x")));
        assert_eq!(
            parse_clipboard_path("file:///C:/Users/Me/My%20File.txt"),
            Some(PathBuf::from("C:/Users/Me/My File.txt"))
        );
        assert_eq!(
            parse_clipboard_path("file://server/share/My%20Dir"),
            Some(PathBuf::from(r"\\server\share\My Dir"))
        );

        // Windows drive and UNC paths.
        assert_eq!(parse_clipboard_path(r"C:\Users\Test"), Some(PathBuf::from(r"C:\Users\Test")));
        assert_eq!(parse_clipboard_path(r"d:/work/dir"), Some(PathBuf::from(r"d:/work/dir")));
        assert_eq!(
            parse_clipboard_path(r"\\server\share\dir"),
            Some(PathBuf::from(r"\\server\share\dir"))
        );

        // Cloud and network URIs.
        for uri in [
            "cloud://nas/Docs",
            "sftp://user@host/srv",
            "webdav://host/x",
            "s3://bucket/key",
            "immich://x/y",
            "cloudreve://host/dir",
        ] {
            assert_eq!(parse_clipboard_path(uri), Some(PathBuf::from(uri)), "{uri}");
            assert!(is_full_path_paste(uri), "{uri}");
        }

        // Ordinary text and relative fragments are not full paths.
        for plain in ["", "   ", "hello world", "src/main.rs", "https://example.com/x", "C:relative", "foo: bar"] {
            assert_eq!(parse_clipboard_path(plain), None, "{plain:?}");
            assert!(!is_full_path_paste(plain), "{plain:?}");
        }
        assert_eq!(parse_clipboard_path("/tmp/a\n/tmp/b"), None);

        assert!(is_full_path_paste("/tmp"));
        assert!(is_full_path_paste(r"C:\Windows"));
        assert!(is_full_path_paste(r"\\server\share"));
        assert!(is_full_path_paste("file:///tmp/x"));
        assert!(is_full_path_paste("  \"/tmp/x\"  "));
    }
}

#[cfg(test)]
mod split_active_tests {
    use super::*;
    use core::prelude::v1::test;
    use folderfox_core::split_tree::SplitAxis;

    #[gpui_kit::test]
    fn clicking_a_row_in_a_nested_split_makes_its_pane_active(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let root = tempfile::tempdir().unwrap();
        let dir = |name: &str| root.path().join(name);
        for name in ["a", "b", "c"] {
            std::fs::create_dir(dir(name)).unwrap();
            std::fs::write(dir(name).join(format!("{name}.txt")), name).unwrap();
        }
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, first) = (slot.clone(), dir("a"));
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| Workspace::build(Some(vec![TabSpec::folder(first)]), window, cx));
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1600.), px(900.)));
        // Focus events are only sent in an active window.
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
        for (name, axis) in [("b", SplitAxis::Horizontal), ("c", SplitAxis::Vertical)] {
            vcx.update(|window, cx| ws.update(cx, |ws, cx| ws.split_active_pane(axis, dir(name), false, window, cx)));
            vcx.run_until_parked();
        }
        let panes: Vec<Entity<FilePane>> = ws.read_with(vcx, |ws, _| {
            ws.tabs[ws.active].layout.all_panes().into_iter().cloned().collect()
        });
        let [a, b, c] = panes.as_slice() else { panic!("three panes") };
        for p in &panes {
            p.update(vcx, |p, cx| p.show_table(cx));
        }
        vcx.run_until_parked();

        // (the active pane, the one F5 and F6 work with, the address bar)
        let state = |vcx: &mut gpui_kit::VisualTestContext| {
            ws.read_with(vcx, |ws, cx| {
                let tab = &ws.tabs[ws.active];
                (tab.active().clone(), tab.inactive().cloned().unwrap(), PathBuf::from(ws.address.read(cx).value().to_string()))
            })
        };
        assert_eq!(state(vcx), (c.clone(), b.clone(), dir("c")), "the pane just opened, then the one it was split from");

        let click = |pane: &Entity<FilePane>, button: MouseButton, vcx: &mut gpui_kit::VisualTestContext| {
            let at = pane.read_with(vcx, |p, _| p.row_point(0));
            vcx.simulate_mouse_down(at, button, Modifiers::default());
        };
        click(a, MouseButton::Left, vcx);
        assert_eq!(state(vcx), (a.clone(), c.clone(), dir("a")), "active from the press on");
        vcx.simulate_mouse_up(a.read_with(vcx, |p, _| p.row_point(0)), MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert_eq!(state(vcx), (a.clone(), c.clone(), dir("a")));
        a.read_with(vcx, |p, _| assert_eq!(p.selected_paths(), [dir("a").join("a.txt")]));

        // F5 copies from the pane clicked into the one active before it.
        vcx.simulate_keystrokes("f5");
        for _ in 0..500 {
            vcx.run_until_parked();
            if dir("c").join("a.txt").is_file() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(dir("c").join("a.txt").is_file(), "copied into the pane active before");
        assert!(!dir("b").join("a.txt").exists() && !dir("a").join("c.txt").exists());

        // The right button and the focus alone (Tab, a dialog closing) count too.
        click(b, MouseButton::Right, vcx);
        assert_eq!(state(vcx), (b.clone(), a.clone(), dir("b")));
        vcx.update(|window, cx| c.update(cx, |p, cx| p.focus(window, cx)));
        vcx.run_until_parked();
        assert_eq!(state(vcx), (c.clone(), b.clone(), dir("c")));

        // Closing the active pane goes back to the one active before it.
        let id = ws.read_with(vcx, |ws, _| ws.tabs[ws.active].layout.active_id());
        vcx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_split_pane(id, window, cx)));
        vcx.run_until_parked();
        assert_eq!(state(vcx), (b.clone(), a.clone(), dir("b")));
    }
    /// A window whose only tab shows `a | (b / c)`, `c` active.
    fn three_panes<'a>(
        root: &Path,
        cx: &'a mut gpui_kit::TestAppContext,
    ) -> (Entity<Workspace>, &'a mut gpui_kit::VisualTestContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        for name in ["a", "b", "c", "d"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, first) = (slot.clone(), root.join("a"));
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| Workspace::build(Some(vec![TabSpec::folder(first)]), window, cx));
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1600.), px(900.)));
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
        for (name, axis) in [("b", SplitAxis::Horizontal), ("c", SplitAxis::Vertical)] {
            let dir = root.join(name);
            vcx.update(|window, cx| ws.update(cx, |ws, cx| assert!(ws.split_active_pane(axis, dir, false, window, cx))));
            vcx.run_until_parked();
        }
        (ws, vcx)
    }

    /// The folders shown in the open tab in tree order, and the active one.
    fn shown(ws: &Entity<Workspace>, vcx: &mut gpui_kit::VisualTestContext) -> (String, String) {
        ws.read_with(vcx, |ws, cx| {
            let name = |p: &Entity<FilePane>| fs::display_name(&p.read(cx).path);
            let tab = &ws.tabs[ws.active];
            assert!(tab.layout.all_panes().iter().all(|p| ws.pane_subs.contains_key(&p.entity_id())));
            assert_eq!(ws.pane_subs.len(), ws.all_panes().len(), "subscriptions of closed panes are dropped");
            (tab.layout.all_panes().into_iter().map(name).collect(), name(tab.active()))
        })
    }

    fn act(
        ws: &Entity<Workspace>,
        vcx: &mut gpui_kit::VisualTestContext,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
    ) -> (String, String) {
        vcx.update(|window, cx| ws.update(cx, |ws, cx| f(ws, window, cx)));
        vcx.run_until_parked();
        shown(ws, vcx)
    }

    fn is(panes: &str, active: &str) -> (String, String) {
        (panes.into(), active.into())
    }

    #[gpui_kit::test]
    fn commands_work_with_three_panes(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = three_panes(root.path(), cx);
        assert_eq!(shown(&ws, vcx), is("abc", "c"));

        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_switch_side(&SwitchSide, w, cx)), is("abc", "a"));
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_switch_side(&SwitchSide, w, cx)), is("abc", "b"));
        // The other one is `a`, active before.
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_swap_panes(&SwapPanes, w, cx)), is("bac", "a"));

        // A copy of the tab has the same three panes and is on its own.
        let copy = act(&ws, vcx, |ws, w, cx| ws.duplicate_tab(ws.active, w, cx));
        assert_eq!(copy, is("bac", "a"));
        ws.read_with(vcx, |ws, _| assert_eq!((ws.tabs.len(), ws.active, ws.all_panes().len()), (2, 1, 6)));
        // Closed and opened again.
        act(&ws, vcx, |ws, w, cx| ws.close_tab(1, w, cx));
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_reopen_tab(&ReopenTab, w, cx)), is("bac", "a"));
        act(&ws, vcx, |ws, w, cx| ws.close_tab(1, w, cx));

        // The first pane is closed: nothing holds it any more.
        let first = ws.read_with(vcx, |ws, _| ws.tabs[0].layout.first().downgrade());
        let id = ws.read_with(vcx, |ws, _| ws.tabs[0].layout.ids()[0]);
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.close_split_pane(id, w, cx)), is("ac", "a"));
        assert!(first.upgrade().is_none(), "the closed pane is still held");

        // The other pane goes to the folder of the active one.
        let (panes, _) = act(&ws, vcx, |ws, w, cx| ws.on_sync_other_pane(&SyncOtherPane, w, cx));
        assert_eq!(panes, "aa");
        // Off and on again.
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_toggle_dual(&ToggleDual, w, cx)), is("a", "a"));
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_toggle_dual(&ToggleDual, w, cx)), is("aa", "a"));
        // The command closes a pane of a pair too, but never the last one.
        for _ in 0..2 {
            let end = act(&ws, vcx, |ws, w, cx| ws.close_split_pane(ws.tabs[ws.active].layout.active_id(), w, cx));
            assert_eq!(end, is("a", "a"));
        }
    }

    #[gpui_kit::test]
    fn focus_regions_and_tabs_on_each_side_with_three_panes(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = three_panes(root.path(), cx);
        act(&ws, vcx, |ws, w, cx| {
            let id = ws.tabs[0].layout.ids()[0];
            ws.activate_split_pane(id, w, cx);
        });
        for next in ["b", "c"] {
            assert_eq!(act(&ws, vcx, |ws, w, cx| ws.cycle_focus_region(true, w, cx)), is("abc", next));
        }
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.cycle_focus_region(false, w, cx)), is("abc", "b"));

        // Tabs on each side: the first pane left, the rest right; the active one stays shown.
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.set_per_pane(true, w, cx)), is("ab", "b"));
        ws.read_with(vcx, |ws, _| assert_eq!(ws.side_tabs.each_ref().map(Vec::len), [1, 2]));
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_swap_panes(&SwapPanes, w, cx)), is("ba", "a"));
        let id = ws.read_with(vcx, |ws, _| ws.tabs[0].layout.active_id());
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.close_split_pane(id, w, cx)), is("ba", "a"), "a side always has a pane");
        act(&ws, vcx, |ws, w, cx| ws.set_per_pane(false, w, cx));
        ws.read_with(vcx, |ws, _| assert_eq!((ws.tabs.len(), ws.all_panes().len()), (2, 3)));
    }

    #[gpui_kit::test]
    fn session_brings_the_split_tree_back(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = three_panes(root.path(), cx);
        let dir = root.path().join("d");
        act(&ws, vcx, |ws, w, cx| ws.navigate(dir, w, cx));
        let saved = ws.read_with(vcx, |ws, cx| ws.session(cx));
        let text = serde_json::to_string(&saved).unwrap();
        let saved: Session = serde_json::from_str(&text).unwrap();
        // What an older build opens: the active pane and the one it works with.
        let name = |p: &Path| fs::display_name(p);
        let tab = &saved.tabs[0];
        assert_eq!((name(&tab.left), tab.right.as_deref().map(name), tab.right_active), ("b".into(), Some("d".into()), true));

        let again = saved.clone();
        let restored = act(&ws, vcx, |ws, w, cx| {
            ws.tabs.clear();
            ws.restore_saved(again, w, cx);
            ws.forget_closed_panes();
        });
        assert_eq!(restored, is("abd", "d"));
        ws.read_with(vcx, |ws, cx| {
            let now = ws.session(cx).tabs[0].layout.clone().unwrap();
            let old = saved.tabs[0].layout.clone().unwrap();
            assert_eq!(now, old, "folders, shares and Back / Forward");
            assert_eq!(ws.tabs[0].layout.columns(), 2);
        });

        // A named workspace is the same thing under a name.
        let named = ws.read_with(vcx, |ws, cx| ws.capture_named_workspace("w", cx));
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.apply_named_workspace(&named, w, cx)), is("abd", "d"));

        // A file of v0.6.4: two panes, the share for all tabs.
        let path = |n: &str| serde_json::to_string(&root.path().join(n)).unwrap();
        let old = format!(r#"{{"active":0,"split":0.3,"tabs":[{{"left":{},"right":{},"right_active":true}}]}}"#, path("a"), path("b"));
        let old: Session = serde_json::from_str(&old).unwrap();
        let restored = act(&ws, vcx, |ws, w, cx| {
            ws.tabs.clear();
            ws.restore_saved(old, w, cx);
            ws.forget_closed_panes();
        });
        assert_eq!(restored, is("ab", "b"));
        ws.read_with(vcx, |ws, _| assert_eq!(ws.tabs[0].layout.dual_ratio(), Some(0.3)));
    }

    #[gpui_kit::test]
    fn tab_completes_address_bar_and_switches_panes_without_blurring(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let root = tempfile::tempdir().unwrap();
        let dir = |name: &str| root.path().join(name);
        for name in ["alpha", "beta"] {
            std::fs::create_dir(dir(name)).unwrap();
        }
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, start) = (slot.clone(), root.path().to_path_buf());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| Workspace::build(Some(vec![TabSpec::folder(start)]), window, cx));
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();

        // 1. Address bar: Tab must complete the suggestion and keep focus inside the input.
        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.address_editing = true;
                let prefix = root.path().join("alp").to_string_lossy().into_owned();
                ws.address.update(cx, |input, cx| input.set_value(prefix, window, cx));
                ws.suggest = vec![dir("alpha")];
                ws.suggest_ix = None;
                ws.address.read(cx).focus_handle(cx).focus(window, cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            assert!(ws.address_editing, "Tab must not blur/collapse the address bar");
            let val = ws.address.read(cx).value().to_string();
            assert!(val.contains("alpha"), "Tab must complete suggestion, got: {val}");
        });

        // 2. Single-pane Workspace: Tab from outside FilePane must refocus active FilePane.
        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.address_editing = false;
                ws.hop_focus.focus(window, cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let pane = ws.read(cx).pane().clone();
            assert!(
                pane.read(cx).focus_handle().is_focused(window),
                "Tab in single-pane Workspace must focus active FilePane instead of walking buttons"
            );
        });

        // 3. Split Workspace: Tab switches to the other pane, Shift+Tab switches back.
        vcx.update(|window, cx| ws.update(cx, |ws, cx| ws.split_active_pane(SplitAxis::Horizontal, dir("beta"), false, window, cx)));
        vcx.run_until_parked();
        let before = ws.read_with(vcx, |ws, _| ws.tabs[ws.active].layout.active_id());
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        let after = ws.read_with(vcx, |ws, _| ws.tabs[ws.active].layout.active_id());
        assert_ne!(before, after, "Tab in split Workspace must switch active pane");
        vcx.simulate_keystrokes("shift-tab");
        vcx.run_until_parked();
        let back = ws.read_with(vcx, |ws, _| ws.tabs[ws.active].layout.active_id());
        assert_eq!(back, before, "Shift+Tab in split Workspace must switch back");
    }
}

#[cfg(test)]
mod input_history_tests {
    use super::InputHistory;
    use core::prelude::v1::test;

    #[test]
    fn push_dedups_moves_repeats_to_end_and_caps_entries() {
        let mut h = InputHistory::default();
        h.push("a");
        h.push("b");
        h.push("a");
        assert_eq!(h.entries, ["b", "a"]);
        for i in 0..60 {
            h.push(&format!("v{i}"));
        }
        assert_eq!(h.entries.len(), 50);
        assert_eq!(h.entries.first().map(String::as_str), Some("v10"));
        assert_eq!(h.entries.last().map(String::as_str), Some("v59"));
        h.push("   ");
        assert_eq!(h.entries.len(), 50);
    }

    #[test]
    fn address_glob_query_detects_masks_and_skips_paths_and_uris() {
        use super::is_address_glob_query;
        assert!(is_address_glob_query("*.jpg"));
        assert!(is_address_glob_query("*invoice*"));
        assert!(is_address_glob_query("report_?.pdf"));
        assert!(!is_address_glob_query(""));
        assert!(!is_address_glob_query("plain"));
        assert!(!is_address_glob_query("/tmp/*.jpg"));
        assert!(!is_address_glob_query(r"C:\Photos\*.png"));
        assert!(!is_address_glob_query("https://example.com/?q=1"));
        assert!(!is_address_glob_query("@work*"));
        assert!(!is_address_glob_query(">ls *.rs"));
    }

    #[test]
    fn prev_next_walk_and_restore_the_draft() {
        let mut h = InputHistory::default();
        h.push("one");
        h.push("two");
        h.push("three");
        assert_eq!(h.prev("draft").as_deref(), Some("three"));
        assert_eq!(h.prev("three").as_deref(), Some("two"));
        assert_eq!(h.prev("two").as_deref(), Some("one"));
        assert_eq!(h.prev("one"), None);
        assert_eq!(h.next().as_deref(), Some("two"));
        assert_eq!(h.next().as_deref(), Some("three"));
        assert_eq!(h.next().as_deref(), Some("draft"));
        assert_eq!(h.next(), None);
        // Editing (or reset) starts again from the newest entry with a fresh draft.
        h.reset();
        assert_eq!(h.next(), None);
        assert_eq!(h.prev("new draft").as_deref(), Some("three"));
        assert_eq!(h.next().as_deref(), Some("new draft"));
    }

    #[test]
    fn empty_history_never_navigates() {
        let mut h = InputHistory::default();
        assert_eq!(h.prev("x"), None);
        assert_eq!(h.next(), None);
        h.push("");
        assert!(h.entries.is_empty());
    }
}
