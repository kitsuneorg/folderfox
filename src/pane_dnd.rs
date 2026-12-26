//! Drag-and-drop state, drag hint and drag preview for `FilePane`.

use super::*;

/// Files being dragged inside FolderFox (between panes, onto folders or the
/// sidebar). Drops from other apps arrive as GPUI's `ExternalPaths`.
#[derive(Clone)]
pub struct DraggedFiles {
    pub paths: Arc<[PathBuf]>,
}

impl DraggedFiles {
    /// The files as an outbound drag to other programs (GPUI does it on
    /// Wayland; Windows uses `dragout`). Only real files on disk qualify.
    /// Reads the disk: not for the window's thread.
    pub(super) fn external_payload(&self) -> Option<ExternalDragPayload> {
        if cfg!(windows) || self.paths.is_empty() {
            return None;
        }
        // Archive entries are not real files yet: extract them to a temporary
        // folder so the platform drag hands out ordinary paths.
        let staged;
        let paths: &[PathBuf] = if self.paths.iter().all(|p| fs::archive::is_inside(p)) {
            staged = crate::dragout::stage_archive_entries(&self.paths)?;
            &staged
        } else {
            if !self.paths.iter().all(|p| on_disk(p) && p.exists()) {
                return None;
            }
            self.paths.as_ref()
        };
        Some(ExternalDragPayload::Files(FileDragPaths::new(paths.iter().map(|p| (p.clone(), p.is_dir())))))
    }
}

/// One row of the Ghost Drop Preview: a name the drop would bring into the
/// destination folder, and whether it would collide with an existing name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GhostDropEntry {
    pub name: String,
    pub conflict: bool,
}

/// Pure preview of dropping `sources` into `dest_dir`: what would be copied,
/// which names collide and (filled asynchronously) their combined size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GhostDropPreview {
    pub dest_dir: PathBuf,
    pub incoming_count: usize,
    pub conflict_count: usize,
    pub total_bytes: Option<u64>,
    pub entries: Vec<GhostDropEntry>,
    pub overflow: usize,
    pub sources: Arc<[PathBuf]>,
    /// Only the accepted (non-same-folder, non-into-itself) source paths.
    pub accepted_sources: Vec<PathBuf>,
}

/// Computes the Ghost Drop Preview without touching the disk.
///
/// Sources already in `dest_dir` or containing `dest_dir` are no-ops and are
/// skipped. Incoming names are deduplicated by `crate::util::name_key`;
/// duplicate incoming names and names already in `existing` count as conflicts.
pub(super) fn compute_ghost_drop(
    sources: &[PathBuf],
    dest_dir: &Path,
    existing: &[Entry],
    max_rows: usize,
) -> Option<GhostDropPreview> {
    if sources.is_empty() {
        return None;
    }
    let mut valid: Vec<(PathBuf, String, String)> = Vec::new();
    for src in sources {
        if src.parent().is_some_and(|parent| crate::util::path_eq(parent, dest_dir)) {
            continue;
        }
        if crate::util::path_starts_with(dest_dir, src) {
            continue;
        }
        let name = match crate::location::Location::parse(src) {
            // Shell device names ask the device on lookup; keep `compute_ghost_drop` pure.
            crate::location::Location::Shell(_) => src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| src.to_string_lossy().into_owned()),
            _ => fs::display_name(src),
        };
        if name.is_empty() {
            continue;
        }
        let key = crate::util::name_key(&name);
        valid.push((src.clone(), name, key));
    }
    if valid.is_empty() {
        return None;
    }
    let existing_keys: HashSet<String> = existing
        .iter()
        .map(|e| crate::util::name_key(&e.name))
        .collect();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (_, _, key) in &valid {
        *counts.entry(key.clone()).or_default() += 1;
    }
    let incoming_count = valid.len();
    let accepted_sources: Vec<PathBuf> = valid.iter().map(|(src, _, _)| src.clone()).collect();
    let mut conflict_count = 0usize;
    let mut seen: HashSet<String> = HashSet::new();
    let mut rows: Vec<(String, GhostDropEntry)> = Vec::new();
    for (_, name, key) in valid {
        let conflict = existing_keys.contains(&key) || counts.get(&key).copied().unwrap_or(0) > 1;
        if conflict {
            conflict_count += 1;
        }
        if seen.insert(key) {
            let lower = name.to_lowercase();
            rows.push((lower, GhostDropEntry { name, conflict }));
        }
    }
    rows.sort_by(|a, b| b.1.conflict.cmp(&a.1.conflict).then_with(|| a.0.cmp(&b.0)));
    rows.truncate(max_rows);
    let entries: Vec<GhostDropEntry> = rows.into_iter().map(|(_, entry)| entry).collect();
    let overflow = incoming_count.saturating_sub(entries.len());
    Some(GhostDropPreview {
        dest_dir: dest_dir.to_path_buf(),
        incoming_count,
        conflict_count,
        total_bytes: None,
        entries,
        overflow,
        sources: Arc::from(sources),
        accepted_sources,
    })
}

/// A column header being dragged to another place.
pub(super) struct DraggedColumn(pub(super) usize);

/// Changes the columns of the Details view for every pane and saves them.
pub(super) fn change_columns(f: impl FnOnce(&mut crate::columns::Columns), cx: &mut App) {
    let mut g = crate::settings::General::get(cx);
    f(&mut g.columns);
    crate::settings::set_general(g, cx);
}

/// Expected action shown on the second line of `DragPreview` while hovering a drop target.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct DragActionHint {
    pub(super) target: Option<PathBuf>,
    pub(super) text: SharedString,
    pub(super) forbidden: bool,
    /// The pane that shows it (none for tabs, the sidebar and the path bar).
    /// The same folder can be open in one pane and be a row of the other, so
    /// the folder alone does not tell whose hint it is.
    pub(super) pane: Option<EntityId>,
}

impl Global for DragActionHint {}

/// Pure, zero-I/O preview of what dropping `sources` onto `dest` will do.
pub(super) fn drag_hint_text(sources: &[PathBuf], dest: &Path, shift: bool, ctrl: bool) -> (SharedString, bool) {
    let dest_loc = crate::location::Location::parse(dest);
    let mods = crate::location::TransferMods { shift, ctrl };
    // Pure filename hint for dropping onto an archive file row on disk.
    let dest_is_archive_row = matches!(dest_loc, crate::location::Location::Local(_))
        && fs::archive::is_archive_name(&fs::display_name(dest).to_lowercase());
    match crate::location::transfer_plan(None, sources, dest, &dest_loc, mods, dest_is_archive_row) {
        Ok(plan) => (crate::location::plan_hint_text(plan, dest).into(), false),
        Err(refusal) => (refusal.message(&dest_loc).into(), true),
    }
}

/// Updates the drag preview action line when hovering or leaving a drop target.
pub(crate) fn update_drag_hint(
    sources: &[PathBuf],
    dest: &Path,
    inside: bool,
    shift: bool,
    ctrl: bool,
    cx: &mut App,
) {
    if inside {
        show_drag_hint(sources, dest, None, shift, ctrl, cx);
    } else if cx
        .try_global::<DragActionHint>()
        .is_some_and(|h| h.pane.is_none() && h.target.as_deref() == Some(dest))
    {
        cx.set_global(DragActionHint::default());
    }
}

/// Shows what dropping `sources` onto `dest` will do.
pub(super) fn show_drag_hint(
    sources: &[PathBuf],
    dest: &Path,
    pane: Option<EntityId>,
    shift: bool,
    ctrl: bool,
    cx: &mut App,
) {
    if !crate::settings::General::get(cx).ui.drag_action_hint {
        clear_drag_hint(cx);
        return;
    }
    let (text, forbidden) = drag_hint_text(sources, dest, shift, ctrl);
    let next = DragActionHint { target: Some(dest.to_path_buf()), text, forbidden, pane };
    if cx.try_global::<DragActionHint>() != Some(&next) {
        cx.set_global(next);
    }
}

/// The drag left `pane`: drops the hint of its background or of its rows.
pub(super) fn leave_pane_drag_hint(pane: EntityId, cx: &mut App) {
    if cx.try_global::<DragActionHint>().is_some_and(|h| h.pane == Some(pane)) {
        cx.set_global(DragActionHint::default());
    }
}

pub(crate) fn clear_drag_hint(cx: &mut App) {
    if cx.try_global::<DragActionHint>().is_some_and(|h| h.target.is_some()) {
        cx.set_global(DragActionHint::default());
    }
}

/// Visual shown at the left of a [`DragPreview`].
#[derive(Clone)]
pub(crate) enum DragVisual {
    /// A lightweight Lucide icon (tabs, column headers, empty drags).
    Icon(Lucide),
    /// One file or folder: a cached thumbnail when available, else its icon.
    Single(DragItemIcon),
    /// Several files: the first item's visual with a small count badge.
    Multiple { first: Option<DragItemIcon>, count: usize },
}

/// Everything needed to draw one file or folder in a drag preview without
/// touching the disk in `render`.
#[derive(Clone)]
pub(crate) struct DragItemIcon {
    pub(super) path: PathBuf,
    pub(super) key: icons::IconKey,
    pub(super) fallback: IconName,
    pub(super) is_dir: bool,
    pub(super) modified: Option<std::time::SystemTime>,
    /// Only ask the thumbnail cache for files that can actually have one.
    pub(super) allow_thumb: bool,
}

impl DragItemIcon {
    pub(super) fn from_entry(base_dir: &Path, e: &Entry, path: PathBuf) -> Self {
        let key = icons::key_for(e.dir().map(PathBuf::as_path).unwrap_or(base_dir), e);
        let allow_thumb = drag_thumb_wanted(&path, e);
        Self {
            path,
            key,
            fallback: if e.is_dir { IconName::Folder } else { IconName::File },
            is_dir: e.is_dir,
            modified: e.modified,
            allow_thumb,
        }
    }

    pub(super) fn from_path(path: PathBuf, is_dir: bool) -> Self {
        let entry = Entry::new(fs::display_name(&path), is_dir, false, 0, None);
        let parent = path.parent().unwrap_or(Path::new(""));
        let key = icons::key_for(parent, &entry);
        Self {
            path,
            key,
            fallback: if is_dir { IconName::Folder } else { IconName::File },
            is_dir,
            modified: None,
            allow_thumb: false,
        }
    }

    /// Non-blocking cache-only lookup for a thumbnail that is already loaded.
    /// Called once when the drag preview is created, never during render.
    pub(super) fn cached_thumb(&self, cx: &App) -> Option<Arc<RenderImage>> {
        if !self.allow_thumb {
            return None;
        }
        let cache = crate::preview::ThumbCache::try_global(cx)?;
        cache.read(cx).peek(&self.path, self.modified)
    }
}

impl DragVisual {
    /// Visual for dragging a Details row or grid cell.
    pub(crate) fn from_entry(base_dir: &Path, e: &Entry, path: PathBuf, count: usize) -> Self {
        let item = DragItemIcon::from_entry(base_dir, e, path);
        if count > 1 {
            Self::Multiple { first: Some(item), count }
        } else {
            Self::Single(item)
        }
    }

    /// Visual for the shelf preview: `folders` holds whether each path is a folder.
    pub(crate) fn from_paths(paths: &[PathBuf], folders: &[bool]) -> Self {
        let first = paths.first().map(|p| {
            DragItemIcon::from_path(p.clone(), folders.first().copied().unwrap_or(false))
        });
        match paths {
            [] => Self::Icon(Lucide::Files),
            [_] => first.map(Self::Single).unwrap_or(Self::Icon(Lucide::File)),
            _ => Self::Multiple { first, count: paths.len() },
        }
    }
}

/// Whether dragging `e` should ask the thumbnail cache for a cached image.
/// Pure: no filesystem access.
pub(super) fn drag_thumb_wanted(path: &Path, e: &Entry) -> bool {
    if e.is_dir {
        return false;
    }
    let kind = fs::Category::of(e);
    let image = kind == fs::Category::Image;
    let video = kind == fs::Category::Video;
    if image {
        return true;
    }
    if !video && !cfg!(windows) && !crate::preview::has_worker_thumbnail(path) {
        return false;
    }
    let cloud = matches!(
        crate::location::Location::parse(path),
        crate::location::Location::Cloud { .. }
    );
    if cloud {
        video && crate::cloud_vfs::has_previews(path)
    } else {
        cfg!(windows) || video || crate::preview::has_worker_thumbnail(path)
    }
}

pub(super) const DRAG_VISUAL_ICON: f32 = 20.;
pub(super) const DRAG_VISUAL_THUMB: f32 = 28.;

/// The small label that follows the mouse during a drag.
pub(crate) struct DragPreview {
    pub(crate) label: SharedString,
    pub(crate) show_hint: bool,
    pub(crate) visual: DragVisual,
    /// Cached thumbnail of the first item, resolved when the preview is built.
    thumb: Option<Arc<RenderImage>>,
}

impl DragPreview {
    pub(crate) fn new(
        label: impl Into<SharedString>,
        show_hint: bool,
        visual: DragVisual,
        cx: &mut App,
    ) -> Self {
        let thumb = match &visual {
            DragVisual::Single(item) => item.cached_thumb(cx),
            DragVisual::Multiple { first: Some(item), .. } => item.cached_thumb(cx),
            _ => None,
        };
        Self { label: label.into(), show_hint, visual, thumb }
    }
}

pub(super) fn render_drag_item(
    item: &DragItemIcon,
    thumb: Option<&Arc<RenderImage>>,
    muted: Hsla,
    primary: Hsla,
    border: Hsla,
    cx: &mut App,
) -> AnyElement {
    let icon_px = crate::ui::s(DRAG_VISUAL_ICON);
    if let Some(image) = thumb {
        let thumb_px = crate::ui::s(DRAG_VISUAL_THUMB);
        return div()
            .size(thumb_px)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .overflow_hidden()
            .border_1()
            .border_color(border)
            .child(
                img(image.clone())
                    .max_w(thumb_px)
                    .max_h(thumb_px)
                    .object_fit(ObjectFit::Contain),
            )
            .into_any_element();
    }
    let color = if item.is_dir { primary } else { muted };
    icons::icon_sized(item.key.clone(), item.fallback.clone(), color, icon_px, cx)
}

pub(super) fn render_drag_visual(
    visual: &DragVisual,
    thumb: Option<&Arc<RenderImage>>,
    muted: Hsla,
    primary: Hsla,
    primary_fg: Hsla,
    border: Hsla,
    cx: &mut App,
) -> AnyElement {
    match visual {
        DragVisual::Icon(name) => div()
            .flex_shrink_0()
            .child(Icon::new(name.clone()).size(crate::ui::s(DRAG_VISUAL_ICON)).text_color(primary))
            .into_any_element(),
        DragVisual::Single(item) => render_drag_item(item, thumb, muted, primary, border, cx),
        DragVisual::Multiple { first, count } => {
            let slot = crate::ui::s(DRAG_VISUAL_THUMB);
            let base = match first {
                Some(item) => render_drag_item(item, thumb, muted, primary, border, cx),
                None => Icon::new(Lucide::Files)
                    .size(crate::ui::s(DRAG_VISUAL_ICON))
                    .text_color(primary)
                    .into_any_element(),
            };
            div()
                .relative()
                .size(slot)
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(base)
                .child(
                    div()
                        .absolute()
                        .right_0()
                        .bottom_0()
                        .h(crate::ui::s(14.))
                        .min_w(crate::ui::s(14.))
                        .px(crate::ui::s(3.))
                        .rounded_full()
                        .bg(primary)
                        .text_color(primary_fg)
                        .text_size(crate::ui::s(9.))
                        .line_height(crate::ui::s(14.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(count.to_string()),
                )
                .into_any_element()
        }
    }
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, border, fg, muted, primary, primary_fg, danger) = (
            theme.popover,
            theme.border,
            theme.popover_foreground,
            theme.muted_foreground,
            theme.primary,
            theme.primary_foreground,
            theme.danger,
        );
        let hint = (self.show_hint && crate::settings::General::get(cx).ui.drag_action_hint)
            .then(|| cx.try_global::<DragActionHint>())
            .flatten()
            .filter(|h| h.target.is_some())
            .cloned();
        let visual = render_drag_visual(&self.visual, self.thumb.as_ref(), muted, primary, primary_fg, border, cx);
        h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .text_sm()
            .shadow_md()
            .child(visual)
            .child(
                v_flex()
                    .gap_0p5()
                    .child(self.label.clone())
                    .when_some(hint, |d, h| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(if h.forbidden { danger } else { muted })
                                .child(h.text),
                        )
                    }),
            )
    }
}

/// Live OS Alt key state on Windows (for external OLE drops where GPUI's
/// cached `window.modifiers()` may lag behind the real keyboard state).
pub(crate) fn os_alt_key_down() -> bool {
    #[cfg(windows)]
    {
        folderfox_win::alt_key_down()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Copies or moves dropped files into `dest`, following Explorer's rules.
pub fn drop_files(paths: Vec<PathBuf>, dest: PathBuf, window: &mut Window, cx: &mut App) {
    // Alt-drop is strictly read-only Ghost Drop Preview across all targets
    // (panes, rows, tabs, breadcrumbs, sidebar) — never start a write.
    if window.modifiers().alt || os_alt_key_down() {
        return;
    }
    // A drop changes the destination folder (or archive listing).
    read_ahead_invalidate_with_children(&dest);
    for p in &paths {
        if let Some(parent) = p.parent() {
            read_ahead_invalidate(parent);
        }
    }
    let m = window.modifiers();
    let dest_loc = crate::location::Location::parse(&dest);
    let dest_is_archive_row = matches!(dest_loc, crate::location::Location::Local(_))
        && fs::archive::is_archive_name(&fs::display_name(&dest).to_lowercase());
    let mods = crate::location::TransferMods { shift: m.shift, ctrl: m.control };
    let plan = match crate::location::transfer_plan(None, &paths, &dest, &dest_loc, mods, dest_is_archive_row) {
        Ok(plan) => plan,
        Err(crate::location::TransferRefusal::EmptySources | crate::location::TransferRefusal::SamePlace) => return,
        Err(refusal) => {
            if !paths.is_empty() && !matches!(refusal, crate::location::TransferRefusal::IntoItself) {
                window.push_notification(refusal.message(&dest_loc), cx);
            }
            return;
        }
    };
    if plan == crate::location::TransferPlan::Recycle {
        run_drop(FileOp::Recycle, paths, None, window, cx);
        return;
    }
    #[allow(unused_mut)]
    let mut paths = paths;
    #[allow(unused_mut)]
    let mut forced_copy = false;
    #[cfg(windows)]
    if let Some(protected) = folderfox_win::archiver_drop::protect_archiver_drop(&paths) {
        paths = protected.paths;
        forced_copy = true;
    }
    let op = if forced_copy { FileOp::Copy } else { plan.to_file_op() };
    crate::debug_log!("drop {paths:?} -> {dest:?}: {op:?}");
    run_drop(op, paths, Some(dest), window, cx);
}

pub(super) fn run_drop(op: FileOp, paths: Vec<PathBuf>, dest: Option<PathBuf>, window: &mut Window, cx: &mut App) {
    let (count, at) = (paths.len(), dest.clone());
    confirm_bulk(op, count, at.as_deref(), window, cx, move |window, cx| {
        let win_id = window.window_handle().window_id().as_u64();
        let outcome = ops::run_for_window(win_id, op, paths.clone(), dest.clone());
        window
            .spawn(cx, async move |cx| {
                if let Ok(Err(e)) = outcome.await {
                    let _ = cx.update(|window, cx| window.push_notification(crate::i18n::say(&e), cx));
                }
            })
            .detach();
    });
}

/// Shared state between the drag start (which stages archive entries on
/// Windows) and the OLE drag that runs when the cursor leaves the window.
pub(super) fn archive_drag_stage() -> &'static std::sync::Mutex<Option<crate::dragout::DragStage>> {
    static CELL: std::sync::OnceLock<std::sync::Mutex<Option<crate::dragout::DragStage>>> =
        std::sync::OnceLock::new();
    CELL.get_or_init(|| std::sync::Mutex::new(None))
}

#[cfg(test)]
thread_local! {
    static LAST_DRAG_PATHS: std::cell::RefCell<Vec<PathBuf>> = std::cell::RefCell::new(Vec::new());
}

#[cfg(test)]
pub(crate) fn last_drag_paths_for_test() -> Vec<PathBuf> {
    LAST_DRAG_PATHS.with(|paths| paths.borrow().clone())
}

/// Makes `el` a source of a file drag (inside FolderFox and out to other apps).
pub(super) fn drag_source(el: Stateful<Div>, dragged: DraggedFiles, visual: DragVisual, in_archive: bool) -> Stateful<Div> {
    // Filled by a worker once the drag starts. A drag that leaves the window
    // before that (a share that no longer answers) stays inside FolderFox;
    // archive drags wait briefly on a condvar so fast drags out of an archive
    // do not race ahead of extraction.
    let is_archive_drag = in_archive && !dragged.paths.is_empty();
    let payload: Arc<(std::sync::Mutex<Option<Option<ExternalDragPayload>>>, std::sync::Condvar)> =
        Arc::new((std::sync::Mutex::new(None), std::sync::Condvar::new()));
    let ready = payload.clone();
    el.on_drag(dragged, move |dragged, _, _, cx| {
        #[cfg(test)]
        LAST_DRAG_PATHS.with(|paths| *paths.borrow_mut() = dragged.paths.to_vec());
        if !cfg!(windows) {
            let (dragged, payload) = (dragged.clone(), payload.clone());
            cx.background_spawn(async move {
                let res = dragged.external_payload();
                let (lock, cv) = &*payload;
                *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
                cv.notify_all();
            })
            .detach();
        }
        if cfg!(windows) {
            if in_archive && !dragged.paths.is_empty() {
                let stage = crate::dragout::DragStage::new();
                *archive_drag_stage().lock().unwrap_or_else(|e| e.into_inner()) = Some(stage.clone());
                let paths = dragged.paths.clone();
                cx.background_spawn(async move {
                    let result = crate::dragout::stage_archive_entries(&paths);
                    stage.finish(result);
                })
                .detach();
            } else {
                *archive_drag_stage().lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
        crate::debug_log!("drag start {:?}", dragged.paths);
        clear_drag_hint(cx);
        let label = match dragged.paths.as_ref() {
            [one] => fs::display_name(one),
            many => trf("Файлов: {}", &[&many.len()]),
        };
        let visual = visual.clone();
        let preview = DragPreview::new(label, true, visual, cx);
        cx.new(move |_| preview)
    })
    .external_drag_payload(move |_: &DraggedFiles, _, _| {
        let (lock, cv) = &*ready;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() && is_archive_drag {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1200);
            while guard.is_none() {
                let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else { break };
                let (g, timeout) = cv.wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner());
                guard = g;
                if timeout.timed_out() {
                    break;
                }
            }
        }
        guard.clone().flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn entry(name: &str) -> Entry {
        Entry::new(name.to_string(), false, false, 0, None)
    }

    #[test]
    fn ghost_drop_normal_drop_sorts_conflicts_first() {
        let sources = vec![PathBuf::from("/src/zebra.txt"), PathBuf::from("/src/alpha.txt")];
        let preview = compute_ghost_drop(&sources, Path::new("/dest"), &[entry("zebra.txt")], 5).unwrap();
        assert_eq!(preview.incoming_count, 2);
        assert_eq!(preview.conflict_count, 1);
        assert_eq!(preview.total_bytes, None);
        assert_eq!(preview.dest_dir, PathBuf::from("/dest"));
        assert_eq!(
            preview.entries,
            vec![
                GhostDropEntry { name: "zebra.txt".into(), conflict: true },
                GhostDropEntry { name: "alpha.txt".into(), conflict: false },
            ]
        );
        assert_eq!(preview.overflow, 0);
        assert_eq!(preview.sources.as_ref(), sources.as_slice());
    }

    #[test]
    fn ghost_drop_duplicate_incoming_names_conflict_and_dedupe() {
        let sources =
            vec![PathBuf::from("/one/a.txt"), PathBuf::from("/two/a.txt"), PathBuf::from("/one/b.txt")];
        let preview = compute_ghost_drop(&sources, Path::new("/dest"), &[], 5).unwrap();
        assert_eq!(preview.incoming_count, 3);
        assert_eq!(preview.conflict_count, 2);
        assert_eq!(
            preview.entries,
            vec![
                GhostDropEntry { name: "a.txt".into(), conflict: true },
                GhostDropEntry { name: "b.txt".into(), conflict: false },
            ]
        );
    }

    #[test]
    fn ghost_drop_filters_same_folder_and_into_itself() {
        let same_folder = vec![PathBuf::from("/dest/inside.txt")];
        assert!(compute_ghost_drop(&same_folder, Path::new("/dest"), &[], 5).is_none());
        let into_itself = vec![PathBuf::from("/dest")];
        assert!(compute_ghost_drop(&into_itself, Path::new("/dest/sub"), &[], 5).is_none());
        let mixed = vec![PathBuf::from("/dest/inside.txt"), PathBuf::from("/other/ok.txt")];
        let preview = compute_ghost_drop(&mixed, Path::new("/dest"), &[], 5).unwrap();
        assert_eq!(preview.incoming_count, 1);
        assert_eq!(preview.entries[0].name, "ok.txt");
    }

    #[test]
    fn ghost_drop_caps_entries_and_reports_overflow() {
        let sources: Vec<PathBuf> = (0..7).map(|i| PathBuf::from(format!("/src/f{i}.txt"))).collect();
        let preview = compute_ghost_drop(&sources, Path::new("/dest"), &[], 5).unwrap();
        assert_eq!(preview.incoming_count, 7);
        assert_eq!(preview.entries.len(), 5);
        assert_eq!(preview.overflow, 2);
        assert_eq!(preview.entries[0].name, "f0.txt");
        assert_eq!(preview.entries[4].name, "f4.txt");
    }

    #[test]
    fn ghost_drop_empty_sources_is_none() {
        assert!(compute_ghost_drop(&[], Path::new("/dest"), &[], 5).is_none());
    }
}
