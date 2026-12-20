//! Colored file tags persisted in `<config>/FolderFox/tags.json`.

use crate::ui::CenteredDialog as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use folderfox_core::tags::{TagDef, TagStore};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::i18n::tr;

pub struct TagsGlobal(pub TagStore);
impl Global for TagsGlobal {}

fn tags_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("tags.json"))
}

pub fn init(cx: &mut App) {
    let store: TagStore = tags_file()
        .map(|f| crate::util::load_json_resilient(&f))
        .unwrap_or_default();
    cx.set_global(TagsGlobal(store));
}

fn save(cx: &App) {
    if let Some(g) = cx.try_global::<TagsGlobal>()
        && let Some(path) = tags_file()
    {
        let _ = crate::util::write_json_atomic(&path, &g.0, false);
    }
}

/// Batches of finished moves/renames `(from, to)` waiting for the UI thread to
/// re-key the tags. Filled from background job threads and from undo/redo.
static PENDING_MOVES: Mutex<Vec<Vec<(PathBuf, PathBuf)>>> = Mutex::new(Vec::new());

/// Queues one batch of `(from, to)` pairs that really moved on disk.
pub fn queue_moves(pairs: &[(PathBuf, PathBuf)]) {
    if pairs.is_empty() {
        return;
    }
    PENDING_MOVES.lock().unwrap_or_else(|e| e.into_inner()).push(pairs.to_vec());
}

fn take_pending() -> Vec<Vec<(PathBuf, PathBuf)>> {
    std::mem::take(&mut *PENDING_MOVES.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Applies one batch simultaneously: goes through temporary keys so swaps
/// (a<->b) do not merge tags. Returns true if anything changed.
pub fn remap_store(store: &mut TagStore, pairs: &[(PathBuf, PathBuf)]) -> bool {
    let tmp = |i: usize| pairs[i].0.with_file_name(format!(".folderfox-tagremap-{i}"));
    let mut changed = false;
    for (i, (from, _)) in pairs.iter().enumerate() {
        changed |= store.rename_path(from, &tmp(i));
    }
    for (i, (_, to)) in pairs.iter().enumerate() {
        changed |= store.rename_path(&tmp(i), to);
    }
    changed
}

/// Re-keys tags for the given moves right away and saves `tags.json` if needed.
pub fn remap(pairs: &[(PathBuf, PathBuf)], cx: &mut App) {
    if !cx.has_global::<TagsGlobal>() || pairs.is_empty() {
        return;
    }
    if cx.update_global::<TagsGlobal, bool>(|g, _| remap_store(&mut g.0, pairs)) {
        save(cx);
    }
}

/// Applies queued batches in order (cheap no-op when the queue is empty).
pub fn apply_pending(cx: &mut App) {
    let batches = take_pending();
    if batches.is_empty() || !cx.has_global::<TagsGlobal>() {
        return;
    }
    let changed = cx.update_global::<TagsGlobal, bool>(|g, _| {
        batches.iter().fold(false, |c, b| remap_store(&mut g.0, b) | c)
    });
    if changed {
        save(cx);
        cx.refresh_windows();
    }
}

/// The name as shown: the built-in tags are stored with Russian names, and
/// one the user has not renamed reads in the current language.
pub(crate) fn shown_name(def: &TagDef) -> String {
    match TagStore::default().defs.iter().any(|d| d.id == def.id && d.name == def.name) {
        true => crate::i18n::label(&def.name).to_string(),
        false => def.name.clone(),
    }
}

pub fn tags_of(path: &Path, cx: &App) -> Vec<TagDef> {
    cx.try_global::<TagsGlobal>()
        .map(|g| g.0.tags_of(path).into_iter().cloned().collect())
        .unwrap_or_default()
}

pub fn open_picker(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    let view = cx.new(|_| TagPickerModal { paths });
    window.open_centered(cx, move |dialog, _, _| {
        dialog.title(tr("Цветные теги")).w(crate::ui::s(360.)).child(view.clone())
    });
}

struct TagPickerModal {
    paths: Vec<PathBuf>,
}

impl Render for TagPickerModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let defs: Vec<TagDef> = cx
            .try_global::<TagsGlobal>()
            .map(|g| g.0.defs.clone())
            .unwrap_or_default();

        let mut list = v_flex().gap_2();
        for (i, def) in defs.into_iter().enumerate() {
            let checked = self.paths.iter().all(|p| {
                cx.try_global::<TagsGlobal>()
                    .is_some_and(|g| g.0.has_tag(p, &def.id))
            });
            let rgb_val = u32::from_str_radix(&def.color, 16).unwrap_or(0x3b82f6);
            let id = def.id.clone();
            list = list.child(
                h_flex()
                    .id(("tag-pick", i))
                    .gap_2()
                    .items_center()
                    .cursor_pointer()
                    .child(Checkbox::new(("tag-chk", i)).checked(checked))
                    .child(div().w(crate::ui::s(12.)).h(crate::ui::s(12.)).rounded_full().bg(gpui_kit::rgb(rgb_val)))
                    .child(div().text_sm().child(shown_name(&def)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let paths = this.paths.clone();
                        let all_set = paths.iter().all(|p| {
                            cx.try_global::<TagsGlobal>()
                                .is_some_and(|g| g.0.has_tag(p, &id))
                        });
                        if cx.has_global::<TagsGlobal>() {
                            let g = cx.global_mut::<TagsGlobal>();
                            for p in &paths {
                                let has = g.0.has_tag(p, &id);
                                if all_set == has {
                                    g.0.toggle(p, &id);
                                }
                            }
                        }
                        save(cx);
                        cx.refresh_windows();
                        cx.notify();
                    })),
            );
        }

        v_flex()
            .gap_3()
            .child(list)
            .child(
                h_flex().justify_end().child(
                    Button::new("tag-close")
                        .small()
                        .primary()
                        .label(tr("Готово"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: `super::*` would pull in gpui's `test` attribute macro.
    use super::remap_store;
    use folderfox_core::tags::TagStore;
    use std::path::{Path, PathBuf};

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn queue_applies_batches_in_order_and_swaps() {
        let mut store = TagStore::default();
        store.toggle(Path::new("/d/a"), "red");
        store.toggle(Path::new("/d/b"), "blue");
        // One batch swapping a and b, then a second batch moving b to c.
        // (The global queue is shared with other tests running in parallel,
        // so the batches are built locally; queue_moves/take_pending only
        // push and drain a Vec.)
        let batches = vec![vec![(p("/d/a"), p("/d/b")), (p("/d/b"), p("/d/a"))], vec![(p("/d/b"), p("/d/c"))]];
        for b in &batches {
            remap_store(&mut store, b);
        }
        assert!(store.has_tag(Path::new("/d/a"), "blue"));
        assert!(store.has_tag(Path::new("/d/c"), "red"));
        assert!(!store.has_tag(Path::new("/d/b"), "red"));
    }
}
