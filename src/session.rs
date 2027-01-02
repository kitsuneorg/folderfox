//! Tabs and panes saved between runs, in `%APPDATA%\FolderFox\session.json`:
//!
//! ```json
//! {"active":0,"tabs":[{"left":"C:\\Users\\x","right":null,"right_active":false}],"preview":false}
//! ```
//!
//! A tab also has its whole split tree in `layout`. `left` / `right` stay for
//! older builds, and are what a file written by one is read from.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use folderfox_core::split_tree::SplitAxis;
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Session {
    pub active: usize,
    pub tabs: Vec<SessionTab>,
    #[serde(default)]
    pub preview: bool,
    /// The preview was closed by hand on an ultrawide window: it does not
    /// open there by itself again.
    #[serde(default)]
    pub wide_preview_off: bool,
    /// Widths of the sidebar and preview, and the dual-pane split (0..1).
    #[serde(default)]
    pub sidebar_w: Option<f32>,
    #[serde(default)]
    pub preview_w: Option<f32>,
    #[serde(default)]
    pub split: Option<f32>,
    #[serde(default)]
    pub pins: Vec<PathBuf>,
    #[serde(default)]
    pub recent_net: Vec<PathBuf>,
    #[serde(default)]
    pub ui_scale: Option<f32>,
    /// Auto UI scale (from the display size). `None` = a session saved before
    /// the setting existed: auto unless the slider was moved off 100%.
    #[serde(default)]
    pub ui_scale_auto: Option<bool>,
    #[serde(default)]
    pub recent: Vec<PathBuf>,
    /// The preview under the panes instead of on the right, and its height.
    #[serde(default)]
    pub preview_bottom: bool,
    #[serde(default)]
    pub preview_h: Option<f32>,
    /// The sidebar shows the folder tree instead of quick access.
    #[serde(default)]
    pub sidebar_tree: bool,
    /// Left navigation collapsed into the slim 48px FolderFox Rail.
    #[serde(default)]
    pub rail_collapsed: bool,
    /// Each pane has its own tabs (dual mode): the tabs of each side and
    /// which one is open.
    #[serde(default)]
    pub per_pane: bool,
    #[serde(default)]
    pub side_tabs: [Vec<PathBuf>; 2],
    #[serde(default)]
    pub side_active: [usize; 2],
    #[serde(default)]
    pub window_bounds: Option<[f32; 4]>,
    #[serde(default)]
    pub maximized: bool,
}

/// A named workspace saved in `<config>/FolderFox/workspaces.json`: the tabs,
/// panes, dual split ratio and preview visibility of one window snapshot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NamedWorkspace {
    pub name: String,
    #[serde(default)]
    pub tabs: Vec<SessionTab>,
    #[serde(default)]
    pub active: usize,
    #[serde(default)]
    pub per_pane: bool,
    #[serde(default)]
    pub side_tabs: [Vec<PathBuf>; 2],
    #[serde(default)]
    pub side_active: [usize; 2],
    /// Left pane share in dual mode (0..1).
    #[serde(default)]
    pub split: Option<f32>,
    #[serde(default)]
    pub preview: bool,
    /// Optional accent color: `#rrggbb` hex or an accent name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl NamedWorkspace {
    /// Tabs in the saved workspace; per-pane workspaces count each side's tabs.
    pub fn tab_count(&self) -> usize {
        if self.per_pane {
            self.side_tabs.iter().map(Vec::len).sum()
        } else {
            self.tabs.len()
        }
    }

    /// Whether the workspace has two panes (dual tab or per-pane sides).
    pub fn has_dual_panes(&self) -> bool {
        self.tabs.iter().any(|t| t.right.is_some())
            || (self.per_pane && self.side_tabs.iter().all(|side| !side.is_empty()))
    }
}

/// Per-pane view settings captured in an in-memory [`WorkspaceSnapshot`].
#[derive(Clone, Debug)]
pub struct PaneViewSpec {
    pub zoom_f: f32,
    pub view: Option<String>,
    pub sort_col: usize,
    pub sort_desc: bool,
}

/// In-memory snapshot of the workspace shown before a switch (including
/// `per_pane` side tabs, splits, preview, and per-pane view settings), kept so
/// the previous workspace can be restored in one click.
#[derive(Clone, Debug)]
pub struct WorkspaceSnapshot {
    pub label: String,
    pub workspace: NamedWorkspace,
    /// Per-tab, per-pane view specs in `all_panes()` order (for normal tabs).
    pub tab_pane_views: Vec<Vec<PaneViewSpec>>,
    /// Per-side, per-pane view specs (for `per_pane` mode).
    pub side_pane_views: [Vec<PaneViewSpec>; 2],
}

/// File body of `workspaces.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct WorkspacesFile {
    #[serde(default)]
    workspaces: Vec<NamedWorkspace>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionTab {
    pub left: PathBuf,
    pub right: Option<PathBuf>,
    #[serde(default)]
    pub right_active: bool,
    /// Old view zoom: index into the 9 levels older builds had. Still
    /// written (rounded) so an older build can load the file.
    #[serde(default)]
    pub zoom: Option<u8>,
    /// View zoom position (continuous); preferred over `zoom`.
    #[serde(default)]
    pub zoom_f: Option<f32>,
    /// "list" or "columns"; other views follow from the zoom.
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default)]
    pub sort_col: Option<usize>,
    #[serde(default)]
    pub sort_desc: Option<bool>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub custom_title: Option<String>,
    /// Active search query restored into the pane (`None` = normal folder view).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_query: Option<String>,
    /// Active search mode key ("auto", "name", "content", "tags", "semantic").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_mode: Option<String>,
    /// All panes of the tab; `None` in files of older builds. Read it with
    /// [`SessionTab::layout_or_pair`].
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient_layout")]
    pub layout: Option<SessionLayout>,
}

/// The panes of a tab: the split tree and which leaf is active.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionLayout {
    pub tree: SessionNode,
    /// Index of the active leaf in tree order (left to right, top to bottom).
    #[serde(default)]
    pub active: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionNode {
    Pane(SessionPane),
    Split {
        axis: SplitAxis,
        /// Share of `first` (0..1).
        ratio: f32,
        first: Box<SessionNode>,
        second: Box<SessionNode>,
    },
}

/// One pane: its folder and the folders of Back / Forward, nearest first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionPane {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub back: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forward: Vec<PathBuf>,
}

/// A layout this build cannot read (damaged, or of a newer version) must not
/// cost the whole session: the tab then opens from `left` / `right`.
fn lenient_layout<'de, D: Deserializer<'de>>(d: D) -> Result<Option<SessionLayout>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).ok())
}

impl SessionTab {
    /// The panes to open: the saved tree, else one or two panes from the
    /// `left` / `right` of an older file, split at `ratio`.
    pub fn layout_or_pair(&self, ratio: f32) -> SessionLayout {
        if let Some(layout) = &self.layout {
            return layout.clone();
        }
        let pane = |path: &PathBuf| SessionNode::Pane(SessionPane { path: path.clone(), ..Default::default() });
        match &self.right {
            Some(right) => SessionLayout {
                tree: SessionNode::Split {
                    axis: SplitAxis::Horizontal,
                    ratio,
                    first: Box::new(pane(&self.left)),
                    second: Box::new(pane(right)),
                },
                active: usize::from(self.right_active),
            },
            None => SessionLayout { tree: pane(&self.left), active: 0 },
        }
    }

    /// The saved view zoom position: the new field, else the old index.
    pub fn zoom_level(&self) -> Option<f32> {
        self.zoom_f
            .filter(|z| z.is_finite())
            .map(crate::pane::clamp_zoom)
            .or(self.zoom.map(crate::pane::zoom_from_old))
    }
}

fn file() -> Option<PathBuf> {
    crate::util::config_dir().map(|dir| dir.join("session.json"))
}

pub fn load() -> Option<Session> {
    load_from(&file()?)
}

/// Loads `session.json`: missing -> `None`; unparsable/empty -> backed up as
/// `.corrupt-<ms>` and `None`; unreadable -> marked so a later save cannot
/// overwrite it with defaults.
fn load_from(path: &Path) -> Option<Session> {
    use folderfox_core::config;
    let text = match config::read_config_retry(path) {
        Ok(text) => {
            config::clear_unreadable(path);
            text
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => {
            config::mark_unreadable(path);
            return None;
        }
    };
    if text.trim().is_empty() {
        if config::backup_corrupt(path).is_none() && path.is_file() {
            config::mark_unreadable(path);
        }
        return None;
    }
    match serde_json::from_str(&text) {
        Ok(session) => Some(session),
        Err(_) => {
            if config::backup_corrupt(path).is_none() && path.is_file() {
                config::mark_unreadable(path);
            }
            None
        }
    }
}

static SESSION_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static SESSION_SAVE_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Writes `session` only if no newer save was requested since `generation`.
/// The caller must hold `SESSION_WRITE_LOCK` so an older background save can
/// never overwrite a newer final save on quit.
fn write_session_generation_locked(
    path: &Path,
    session: &Session,
    generation: u64,
    _write_guard: &std::sync::MutexGuard<'_, ()>,
) -> std::io::Result<()> {
    if generation < SESSION_SAVE_GENERATION.load(std::sync::atomic::Ordering::Acquire) {
        return Ok(());
    }
    crate::util::write_json_atomic(path, session, false)
}

fn write_session_generation(path: &Path, session: &Session, generation: u64) -> std::io::Result<()> {
    let guard = SESSION_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    write_session_generation_locked(path, session, generation, &guard)
}

/// Advances the session save generation and returns the new value.
pub fn next_save_generation() -> u64 {
    SESSION_SAVE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1
}

/// Writes `session` only if no newer save was requested since `generation`.
pub fn save_with_generation(session: &Session, generation: u64) -> std::io::Result<()> {
    // The file-chooser window must not overwrite the main window's tabs.
    if crate::picker::active() {
        return Ok(());
    }
    // Nor a window opened for one folder (`folderfox <dir>` with single-instance
    // off): it did not restore the session either. The primary instance
    // restores and saves normally, the folder is just one more tab.
    if crate::instance::has_start_args() && !crate::instance::is_primary() {
        return Ok(());
    }
    let path = file().ok_or_else(|| std::io::Error::other("no config dir"))?;
    write_session_generation(&path, session, generation)
}

/// Writes atomically (temp file + rename) so a crash never leaves half a file.
pub fn save(session: &Session) -> std::io::Result<()> {
    save_with_generation(session, next_save_generation())
}

#[cfg(test)]
fn save_to(path: &Path, session: &Session) -> std::io::Result<()> {
    crate::util::write_json_atomic(path, session, false)
}

fn workspaces_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|dir| dir.join("workspaces.json"))
}

/// Saved named workspaces, in the order they were first added.
pub fn load_workspaces() -> Vec<NamedWorkspace> {
    let Some(path) = workspaces_file() else { return Vec::new() };
    let file: WorkspacesFile = crate::util::load_json_resilient(&path);
    file.workspaces
        .into_iter()
        .filter(|w| !w.name.trim().is_empty())
        .collect()
}

const WORKSPACES_CACHE_TTL: Duration = Duration::from_secs(3);

static WORKSPACES_CACHE: OnceLock<Mutex<Option<(Instant, Vec<NamedWorkspace>)>>> = OnceLock::new();

fn workspaces_cache() -> &'static Mutex<Option<(Instant, Vec<NamedWorkspace>)>> {
    WORKSPACES_CACHE.get_or_init(|| Mutex::new(None))
}

/// Cached [`load_workspaces`] for the sidebar: never reads the disk on every
/// render (short TTL, invalidated whenever `save_workspaces` succeeds).
pub fn load_named_workspaces() -> Vec<NamedWorkspace> {
    let mut guard = workspaces_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, list)) = guard.as_ref()
        && at.elapsed() < WORKSPACES_CACHE_TTL
    {
        return list.clone();
    }
    let list = load_workspaces();
    *guard = Some((Instant::now(), list.clone()));
    list
}

/// Drops the cached named-workspace list.
pub fn invalidate_workspaces_cache() {
    if let Ok(mut guard) = workspaces_cache().lock() {
        *guard = None;
    }
}

/// Writes the named workspaces atomically (temp file + rename).
pub fn save_workspaces(list: &[NamedWorkspace]) -> std::io::Result<()> {
    let path = workspaces_file().ok_or_else(|| std::io::Error::other("no config dir"))?;
    let res = crate::util::write_json_atomic(
        &path,
        &WorkspacesFile { workspaces: list.to_vec() },
        false,
    );
    if res.is_ok() {
        invalidate_workspaces_cache();
    }
    res
}

/// Adds `ws` or replaces the saved workspace with the same name in place.
/// Returns the saved index; `None` when the trimmed name is empty.
pub fn upsert_workspace(list: &mut Vec<NamedWorkspace>, mut ws: NamedWorkspace) -> Option<usize> {
    ws.name = ws.name.trim().to_string();
    if ws.name.is_empty() {
        return None;
    }
    if let Some(ix) = list.iter().position(|w| w.name == ws.name) {
        list[ix] = ws;
        Some(ix)
    } else {
        list.push(ws);
        Some(list.len() - 1)
    }
}

/// Removes the workspace with `name`; false when there was none.
pub fn remove_workspace(list: &mut Vec<NamedWorkspace>, name: &str) -> bool {
    let before = list.len();
    list.retain(|w| w.name != name);
    list.len() != before
}

// ---- Pin groups -----------------------------------------------------------

/// A collapsible group of pinned folders in the sidebar, stored in
/// `<config>/FolderFox/pin_groups.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PinGroup {
    pub name: String,
    #[serde(default)]
    pub collapsed: bool,
    #[serde(default)]
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PinGroupsFile {
    #[serde(default)]
    groups: Vec<PinGroup>,
}

fn pin_groups_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|dir| dir.join("pin_groups.json"))
}

static PIN_GROUPS_CACHE: OnceLock<Mutex<Option<(PathBuf, Vec<PinGroup>)>>> = OnceLock::new();

fn pin_groups_cache() -> &'static Mutex<Option<(PathBuf, Vec<PinGroup>)>> {
    PIN_GROUPS_CACHE.get_or_init(|| Mutex::new(None))
}

fn load_pin_groups_from(path: &Path) -> Vec<PinGroup> {
    if !path.is_file() {
        return Vec::new();
    }
    let file: PinGroupsFile = crate::util::load_json_resilient(path);
    file.groups
        .into_iter()
        .filter(|g| !g.name.trim().is_empty())
        .collect()
}

fn save_pin_groups_to(path: &Path, groups: &[PinGroup]) -> std::io::Result<()> {
    crate::util::write_json_atomic(path, &PinGroupsFile { groups: groups.to_vec() }, false)
}

fn assign_pin_group(groups: &mut Vec<PinGroup>, path: &Path, name: &str) {
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    for g in groups.iter_mut() {
        g.paths.retain(|p| !crate::util::path_eq(p, path));
    }
    if let Some(group) = groups.iter_mut().find(|g| g.name == name) {
        group.paths.push(path.to_path_buf());
    } else {
        groups.push(PinGroup {
            name: name.to_string(),
            collapsed: false,
            paths: vec![path.to_path_buf()],
        });
    }
}

fn unassign_pin_from_group(groups: &mut Vec<PinGroup>, path: &Path) {
    for group in groups.iter_mut() {
        group.paths.retain(|p| !crate::util::path_eq(p, path));
    }
}

fn toggle_group_collapsed(groups: &mut Vec<PinGroup>, name: &str) -> Option<bool> {
    let group = groups.iter_mut().find(|g| g.name == name)?;
    group.collapsed = !group.collapsed;
    Some(group.collapsed)
}

fn cached_pin_groups(path: &Path) -> Vec<PinGroup> {
    let mut guard = pin_groups_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_path, list)) = guard.as_ref()
        && cached_path == path
    {
        return list.clone();
    }
    let list = load_pin_groups_from(path);
    *guard = Some((path.to_path_buf(), list.clone()));
    list
}

fn edit_pin_groups(edit: impl FnOnce(&mut Vec<PinGroup>)) -> std::io::Result<()> {
    let path = pin_groups_file().ok_or_else(|| std::io::Error::other("no config dir"))?;
    let mut list = cached_pin_groups(&path);
    edit(&mut list);
    save_pin_groups_to(&path, &list)?;
    let mut guard = pin_groups_cache().lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some((path, list));
    Ok(())
}

/// All pin groups, from the in-memory cache (loads `pin_groups.json` once).
pub fn pin_groups() -> Vec<PinGroup> {
    let Some(path) = pin_groups_file() else { return Vec::new() };
    cached_pin_groups(&path)
}

/// Puts `path` into the group `group_name` (creating it if needed), removing
/// `path` from any other group first.
pub fn set_pin_group(path: &Path, group_name: &str) -> std::io::Result<()> {
    let name = group_name.trim();
    if name.is_empty() {
        return remove_pin_from_group(path);
    }
    edit_pin_groups(|groups| assign_pin_group(groups, path, name))
}

/// Removes `path` from whichever pin group holds it.
pub fn remove_pin_from_group(path: &Path) -> std::io::Result<()> {
    edit_pin_groups(|groups| unassign_pin_from_group(groups, path))
}

/// Flips a group's collapsed flag and returns its new state.
pub fn toggle_pin_group_collapsed(name: &str) -> std::io::Result<bool> {
    let mut new_state = None;
    edit_pin_groups(|groups| new_state = toggle_group_collapsed(groups, name))?;
    Ok(new_state.unwrap_or(false))
}

/// The manual UI scale a session asks for; `None` = automatic.
pub fn manual_scale(ui_scale: Option<f32>, auto: Option<bool>) -> Option<f32> {
    let manual = ui_scale.filter(|v| v.is_finite()).map(|v| v.clamp(crate::ui::SCALE_MIN, crate::ui::SCALE_MAX));
    match auto {
        Some(true) => None,
        Some(false) => Some(manual.unwrap_or(1.)),
        None => manual.filter(|v| (v - 1.).abs() > 0.001),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_session_is_backed_up_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("folderfox-session-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        let broken = "{ not valid json";
        std::fs::write(&path, broken).unwrap();

        assert!(load_from(&path).is_none());
        let backups: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("session.json.corrupt-")))
            .collect();
        assert_eq!(backups.len(), 1, "corrupt session must be backed up");
        assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), broken);
        assert!(!path.exists());

        // A later save writes a fresh file but never touches the backup.
        let mut session = Session::default();
        session.preview = true;
        save_to(&path, &session).unwrap();
        assert!(load_from(&path).unwrap().preview);
        assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), broken);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_session_is_never_overwritten() {
        let dir = std::env::temp_dir().join(format!("folderfox-session-unreadable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        let raw = [0xff, 0xfe, 0x80];
        std::fs::write(&path, raw).unwrap();

        assert!(load_from(&path).is_none());
        assert!(save_to(&path, &Session::default()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        folderfox_core::config::clear_unreadable(&path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_session_generation_is_discarded() {
        static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let old = Session::default();
        let latest = Session { preview: true, ..Default::default() };

        // An older background save enters first, then a newer final save is
        // scheduled before the old one gets the write lock.
        let old_generation =
            SESSION_SAVE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        let latest_generation =
            SESSION_SAVE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        write_session_generation(&path, &latest, latest_generation).unwrap();
        write_session_generation(&path, &old, old_generation).unwrap();
        assert!(load_from(&path).unwrap().preview);
    }

    #[test]
    fn scale_setting_compat() {
        // Old sessions: no flag. Untouched slider (1.0 or missing) = auto.
        let old: Session = serde_json::from_str(r#"{"active":0,"tabs":[],"ui_scale":1.0}"#).unwrap();
        assert_eq!(manual_scale(old.ui_scale, old.ui_scale_auto), None);
        let old: Session = serde_json::from_str(r#"{"active":0,"tabs":[]}"#).unwrap();
        assert_eq!(manual_scale(old.ui_scale, old.ui_scale_auto), None);
        let old: Session = serde_json::from_str(r#"{"active":0,"tabs":[],"ui_scale":1.25}"#).unwrap();
        assert_eq!(manual_scale(old.ui_scale, old.ui_scale_auto), Some(1.25));
        // New sessions keep an explicit manual 100%.
        assert_eq!(manual_scale(Some(1.), Some(false)), Some(1.));
        assert_eq!(manual_scale(Some(1.4), Some(true)), None);
        assert_eq!(manual_scale(Some(9.), Some(false)), Some(2.0));
    }

    #[test]
    fn zoom_setting_compat() {
        let tab = |json: &str| -> SessionTab { serde_json::from_str(json).unwrap() };
        // Old file: only the u8 index (old level 4 = the 36 px rows).
        let old = tab(r#"{"left":"/a","right":null,"zoom":4}"#);
        assert_eq!(old.zoom_f, None);
        assert_eq!(old.zoom_level(), Some(crate::pane::zoom_from_old(4)));
        // No zoom at all.
        assert_eq!(tab(r#"{"left":"/a","right":null}"#).zoom_level(), None);
        // The new field wins over the old index.
        let new = tab(r#"{"left":"/a","right":null,"zoom":3,"zoom_f":4.5}"#);
        assert_eq!(new.zoom_level(), Some(4.5));
        // Garbage is clamped / ignored.
        let big = tab(r#"{"left":"/a","right":null,"zoom_f":99.0}"#);
        assert_eq!(big.zoom_level(), Some(crate::pane::ZOOM_MAX));
        // A fractional position is written back as the nearest old index and
        // an older build (unknown field ignored) still loads the file.
        let json = serde_json::to_string(&SessionTab {
            view: None,
            left: "/a".into(),
            right: None,
            right_active: false,
            zoom: Some(crate::pane::zoom_to_old(4.5)),
            zoom_f: Some(4.5),
            sort_col: None,
            sort_desc: None,
            pinned: false,
            custom_title: None,
            search_query: None,
            search_mode: None,
            layout: None,
        })
        .unwrap();
        assert!(json.contains(&format!("\"zoom\":{}", crate::pane::zoom_to_old(4.5))), "{json}");
        let back = tab(&json);
        assert_eq!(back.zoom_level(), Some(4.5));
    }

    #[test]
    fn session_tab_search_serde_roundtrip_and_compat() {
        // Legacy session JSON without search fields still parses cleanly.
        let legacy: SessionTab = serde_json::from_str(r#"{"left":"/a","right":null}"#).unwrap();
        assert_eq!(legacy.search_query, None);
        assert_eq!(legacy.search_mode, None);
        let legacy_json = serde_json::to_string(&legacy).unwrap();
        assert!(!legacy_json.contains("search_query"));
        assert!(!legacy_json.contains("search_mode"));

        // New fields roundtrip accurately.
        let active = SessionTab {
            left: "/projects".into(),
            search_query: Some("report 2027".into()),
            search_mode: Some("content".into()),
            ..Default::default()
        };
        let json = serde_json::to_string(&active).unwrap();
        let back: SessionTab = serde_json::from_str(&json).unwrap();
        assert_eq!(back.search_query.as_deref(), Some("report 2027"));
        assert_eq!(back.search_mode.as_deref(), Some("content"));
    }

    #[test]
    fn roundtrip_and_defaults() {
        let s: Session =
            serde_json::from_str(r#"{"active":1,"tabs":[{"left":"/a","right":"/b"}]}"#).unwrap();
        assert_eq!(s.active, 1);
        assert!(!s.preview);
        assert!(!s.tabs[0].right_active);
        assert_eq!(s.tabs[0].right.as_deref(), Some(std::path::Path::new("/b")));
        let back: Session = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.tabs.len(), 1);
    }

    #[test]
    fn old_two_pane_file_opens_as_a_tree() {
        let s: Session = serde_json::from_str(
            r#"{"active":0,"split":0.3,"tabs":[
                {"left":"/a","right":"/b","right_active":true},
                {"left":"/c","right":null,"right_active":false}]}"#,
        )
        .unwrap();
        let pane = |p: &str| SessionNode::Pane(SessionPane { path: p.into(), ..Default::default() });
        assert!(s.tabs.iter().all(|t| t.layout.is_none()));
        let dual = SessionLayout {
            tree: SessionNode::Split {
                axis: SplitAxis::Horizontal,
                ratio: 0.3,
                first: Box::new(pane("/a")),
                second: Box::new(pane("/b")),
            },
            active: 1,
        };
        assert_eq!(s.tabs[0].layout_or_pair(s.split.unwrap()), dual);
        assert_eq!(s.tabs[1].layout_or_pair(0.3), SessionLayout { tree: pane("/c"), active: 0 });
    }

    #[test]
    fn split_tree_roundtrip_and_older_builds() {
        let json = r#"{"left":"/a","right":"/c","right_active":true,"layout":{"active":2,"tree":{"split":{
            "axis":"Horizontal","ratio":0.25,
            "first":{"pane":{"path":"/a","back":["/x","/"],"forward":["/a/b"]}},
            "second":{"split":{"axis":"Vertical","ratio":0.5,
                "first":{"pane":{"path":"/b"}},"second":{"pane":{"path":"/c"}}}}}}}}"#;
        let tab: SessionTab = serde_json::from_str(json).unwrap();
        let layout = tab.layout_or_pair(0.5);
        assert_eq!(layout.active, 2);
        let SessionNode::Split { axis: SplitAxis::Horizontal, ratio, first, second } = &layout.tree else { panic!() };
        assert_eq!(*ratio, 0.25);
        let SessionNode::Pane(a) = first.as_ref() else { panic!() };
        assert_eq!((a.back.len(), a.forward.len()), (2, 1));
        assert!(matches!(second.as_ref(), SessionNode::Split { axis: SplitAxis::Vertical, .. }));
        let text = serde_json::to_string(&tab).unwrap();
        assert_eq!(serde_json::from_str::<SessionTab>(&text).unwrap(), tab);

        // What v0.6.4 reads: the same file, without the field it does not know.
        #[derive(Deserialize)]
        struct OldTab {
            left: PathBuf,
            right: Option<PathBuf>,
            right_active: bool,
        }
        let old: OldTab = serde_json::from_str(&text).unwrap();
        assert_eq!((old.left, old.right, old.right_active), ("/a".into(), Some("/c".into()), true));
    }

    #[test]
    fn unreadable_layout_falls_back_to_the_pair() {
        for layout in [r#"null"#, r#"{"tree":{"grid":[]}}"#, r#"{"active":-1}"#, r#"7"#] {
            let json = format!(r#"{{"active":0,"tabs":[{{"left":"/a","right":"/b","layout":{layout}}}]}}"#);
            let s: Session = serde_json::from_str(&json).unwrap();
            assert_eq!(s.tabs[0].layout, None, "{layout}");
            assert!(matches!(s.tabs[0].layout_or_pair(0.5).tree, SessionNode::Split { .. }));
        }
    }

    #[test]
    fn named_workspace_roundtrip_and_defaults() {
        let ws = NamedWorkspace {
            name: "Work".into(),
            tabs: vec![
                SessionTab {
                    left: "/work/a".into(),
                    right: Some("/work/b".into()),
                    right_active: true,
                    zoom: Some(4),
                    zoom_f: Some(4.5),
                    view: Some("columns".into()),
                    sort_col: Some(1),
                    sort_desc: Some(true),
                    pinned: true,
                    custom_title: Some("Project".into()),
                    search_query: Some("*.rs".into()),
                    search_mode: Some("name".into()),
                    layout: None,
                },
                SessionTab {
                    left: "/work/c".into(),
                    right: None,
                    right_active: false,
                    zoom: None,
                    zoom_f: None,
                    view: None,
                    sort_col: None,
                    sort_desc: None,
                    pinned: false,
                    custom_title: None,
                    search_query: None,
                    search_mode: None,
                    layout: None,
                },
            ],
            active: 1,
            per_pane: false,
            side_tabs: [vec!["/work/a".into()], vec!["/work/b".into()]],
            side_active: [0, 0],
            split: Some(0.4),
            preview: true,
            color: Some("#3b82f6".into()),
        };
        assert_eq!(ws.tab_count(), 2);
        assert!(ws.has_dual_panes());
        let json = serde_json::to_string(&ws).unwrap();
        let back: NamedWorkspace = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ws);
        assert_eq!(back.tabs[0].custom_title.as_deref(), Some("Project"));
        assert!(back.tabs[0].pinned);
        assert_eq!(back.split, Some(0.4));
        assert!(back.preview);
        assert_eq!(back.color.as_deref(), Some("#3b82f6"));

        // A minimal old/hand-written entry gets defaults for every new field.
        let minimal: NamedWorkspace = serde_json::from_str(r#"{"name":"Home"}"#).unwrap();
        assert_eq!(minimal.tab_count(), 0);
        assert!(!minimal.has_dual_panes());
        assert!(!minimal.preview);
        assert_eq!(minimal.active, 0);
        assert_eq!(minimal.color, None);
        // An absent color is skipped on write, keeping old readers happy.
        assert!(!serde_json::to_string(&minimal).unwrap().contains("color"));
    }

    #[test]
    fn pin_groups_roundtrip_and_assignments() {
        let dir = std::env::temp_dir().join(format!("folderfox-pin-groups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pin_groups.json");

        assert!(load_pin_groups_from(&path).is_empty());
        let mut groups = Vec::new();
        assign_pin_group(&mut groups, Path::new("/a"), " Work ");
        assign_pin_group(&mut groups, Path::new("/b"), "Work");
        assign_pin_group(&mut groups, Path::new("/b"), "Play");
        assert_eq!(groups.len(), 2);
        let work = groups.iter().find(|g| g.name == "Work").unwrap();
        assert_eq!(work.paths, vec![PathBuf::from("/a")]);
        assert!(!work.collapsed);
        let play = groups.iter().find(|g| g.name == "Play").unwrap();
        assert_eq!(play.paths, vec![PathBuf::from("/b")]);
        // A blank name does not create a group.
        assign_pin_group(&mut groups, Path::new("/c"), "   ");
        assert_eq!(groups.len(), 2);
        assert_eq!(toggle_group_collapsed(&mut groups, "Work"), Some(true));
        assert_eq!(toggle_group_collapsed(&mut groups, "missing"), None);

        save_pin_groups_to(&path, &groups).unwrap();
        let back = load_pin_groups_from(&path);
        assert_eq!(back, groups);
        assert!(back.iter().find(|g| g.name == "Work").unwrap().collapsed);

        unassign_pin_from_group(&mut groups, Path::new("/b"));
        assert!(groups.iter().find(|g| g.name == "Play").unwrap().paths.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn named_workspace_upsert_and_delete() {
        let mut list = Vec::new();
        let first = NamedWorkspace { name: " Work ".into(), preview: true, ..Default::default() };
        assert_eq!(upsert_workspace(&mut list, first), Some(0));
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Work");

        // Same name (trimmed) updates in place instead of duplicating.
        let tabs = vec![SessionTab {
            left: "/new".into(),
            right: None,
            right_active: false,
            zoom: None,
            zoom_f: None,
            view: None,
            sort_col: None,
            sort_desc: None,
            pinned: false,
            custom_title: None,
            search_query: None,
            search_mode: None,
            layout: None,
        }];
        let updated = NamedWorkspace { name: "Work".into(), tabs: tabs.clone(), split: Some(0.6), ..Default::default() };
        assert_eq!(upsert_workspace(&mut list, updated), Some(0));
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].tabs, tabs);
        assert_eq!(list[0].split, Some(0.6));
        assert!(!list[0].preview);

        // Empty names are refused; a different name appends.
        assert_eq!(upsert_workspace(&mut list, NamedWorkspace { name: "   ".into(), ..Default::default() }), None);
        assert_eq!(upsert_workspace(&mut list, NamedWorkspace { name: "Play".into(), ..Default::default() }), Some(1));
        assert_eq!(list.len(), 2);

        // Delete by name, idempotent when missing.
        assert!(remove_workspace(&mut list, "Work"));
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Play");
        assert!(!remove_workspace(&mut list, "Work"));
        assert!(remove_workspace(&mut list, "Play"));
        assert!(list.is_empty());
    }

    #[test]
    fn workspaces_file_roundtrip_and_resilience() {
        let file = WorkspacesFile {
            workspaces: vec![NamedWorkspace {
                name: "Two".into(),
                tabs: vec![
                    SessionTab {
                        left: "/a".into(),
                        right: Some("/b".into()),
                        right_active: false,
                        zoom: None,
                        zoom_f: None,
                        view: None,
                        sort_col: None,
                        sort_desc: None,
                        pinned: true,
                        custom_title: None,
                        search_query: None,
                        search_mode: None,
                        layout: None,
                    },
                ],
                split: Some(0.55),
                preview: true,
                ..Default::default()
            }],
        };
        let json = serde_json::to_string(&file).unwrap();
        let back: WorkspacesFile = serde_json::from_str(&json).unwrap();
        assert_eq!(back.workspaces.len(), 1);
        assert_eq!(back.workspaces[0].name, "Two");
        assert_eq!(back.workspaces[0].split, Some(0.55));
        assert!(back.workspaces[0].has_dual_panes());
        // Missing "workspaces" key reads as an empty list.
        let empty: WorkspacesFile = serde_json::from_str("{}").unwrap();
        assert!(empty.workspaces.is_empty());
    }
}

// Ignored benchmarks, see docs/DEVELOPING.md.
#[cfg(test)]
#[path = "session_bench.rs"]
mod bench;
