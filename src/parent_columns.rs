//! The "Columns" view: the parent folders of a pane as columns left of its
//! list. The list itself stays an ordinary pane with all its features.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::{ActiveTheme as _, Icon, IconName, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::fs::{self, Entry};
use crate::icons;
use crate::pane::FilePane;
use crate::settings::General;

const COL_W: f32 = 200.;
const MIN_LIST_W: f32 = 240.;
const ROW_H: f32 = 26.;
const MAX_COLS: usize = 4;

/// Maximum number of parent columns that fit in a pane slot of logical width
/// `pane_width` while keeping at least [`MIN_LIST_W`] for the active folder.
pub(crate) fn visible_parent_cols(pane_width: f32) -> usize {
    if !pane_width.is_finite() || pane_width < MIN_LIST_W + COL_W {
        return 0;
    }
    (((pane_width - MIN_LIST_W) / COL_W).floor() as usize).min(MAX_COLS)
}

struct Column {
    dir: PathBuf,
    items: Arc<Vec<Entry>>,
    /// The item the next column (or the pane) shows.
    open: PathBuf,
    scroll: UniformListScrollHandle,
}

pub struct ParentColumns {
    pane: WeakEntity<FilePane>,
    path: PathBuf,
    cols: Vec<Column>,
    show_hidden: (bool, bool),
    slot_width: Rc<Cell<f32>>,
    _load: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

/// The folders above `path` with the child that leads to it, topmost first.
fn chain(path: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut out = Vec::new();
    let mut child = path.to_path_buf();
    while let Some(dir) = fs::parent_of(&child).filter(|_| out.len() < MAX_COLS) {
        out.push((dir.clone(), child));
        child = dir;
    }
    out.reverse();
    out
}

impl ParentColumns {
    pub fn new(pane: &Entity<FilePane>, path: PathBuf, cx: &mut Context<Self>) -> Self {
        let subs = vec![
            cx.observe(pane, |this, pane, cx| {
                let path = pane.read(cx).path.clone();
                if path != this.path {
                    this.path = path;
                    this.load(cx);
                }
            }),
            cx.observe_global::<General>(|this, cx| {
                let g = General::get(cx);
                if this.show_hidden != (g.show_hidden, g.show_system) {
                    this.load(cx);
                }
            }),
        ];
        let mut this = Self {
            pane: pane.downgrade(),
            path,
            cols: Vec::new(),
            show_hidden: (false, false),
            slot_width: Rc::new(Cell::new(0.)),
            _load: None,
            _subs: subs,
        };
        this.load(cx);
        this
    }

    /// Shared cell populated by the workspace pane slot with its painted width.
    pub fn slot_width(&self) -> Rc<Cell<f32>> {
        self.slot_width.clone()
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let g = General::get(cx);
        self.show_hidden = (g.show_hidden, g.show_system);
        let (hidden, system) = self.show_hidden;
        let chain = chain(&self.path);
        // Columns still on screen keep their items and place until re-read.
        self.cols = chain
            .iter()
            .filter_map(|(dir, open)| {
                let old = self.cols.iter().find(|c| c.dir == *dir)?;
                Some(Column { dir: dir.clone(), items: old.items.clone(), open: open.clone(), scroll: old.scroll.clone() })
            })
            .collect();
        cx.notify();
        self._load = Some(cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    chain
                        .into_iter()
                        .map(|(dir, open)| {
                            let mut items = fs::list_dir(&dir).unwrap_or_default();
                            items.retain(|e| (hidden || !e.hidden) && (system || !e.system));
                            items.sort_by(|a, b| {
                                b.is_dir.cmp(&a.is_dir).then_with(|| fs::natural_cmp(&a.sort_name(), &b.sort_name()))
                            });
                            (dir, open, items)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.cols = read
                    .into_iter()
                    .map(|(dir, open, items)| {
                        let old = this.cols.iter().find(|c| c.dir == dir);
                        let scroll = old.map(|c| c.scroll.clone()).unwrap_or_default();
                        if let Some(i) = items.iter().position(|e| path_of(&dir, e) == open) {
                            // A column already on screen moves only when it has to.
                            let how = if old.is_some() { ScrollStrategy::Nearest } else { ScrollStrategy::Center };
                            scroll.scroll_to_item(i, how);
                        }
                        Column { dir, items: Arc::new(items), open, scroll }
                    })
                    .collect();
                cx.notify();
            });
        }));
    }

    fn rows(&self, ix: usize, range: std::ops::Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(col) = self.cols.get(ix) else { return Vec::new() };
        let theme = cx.theme();
        let (active, hover, muted, primary) =
            (theme.list_active, theme.list_hover, theme.muted_foreground, theme.primary);
        let extensions = General::get(cx).show_extensions;
        range
            .filter_map(|i| {
                let e = col.items.get(i)?;
                let path = path_of(&col.dir, e);
                let open = path == col.open;
                let icon = icons::icon_sized(
                    icons::key_for(&col.dir, e),
                    if e.is_dir { IconName::Folder } else { IconName::File },
                    if e.is_dir { primary } else { muted },
                    crate::ui::s(16.),
                    cx,
                );
                let (pane, is_dir, name, dir) = (self.pane.clone(), e.is_dir, e.key(), col.dir.clone());
                Some(
                    h_flex()
                        .id(("parent-row", i))
                        .w_full()
                        .h(crate::ui::s(ROW_H))
                        .px_2()
                        .gap_2()
                        .rounded_sm()
                        .cursor_pointer()
                        .when(open, |d| d.bg(active))
                        .when(!open, |d| d.hover(move |s| s.bg(hover)))
                        .when(e.hidden, |d| d.opacity(0.55))
                        .child(icon)
                        .child(div().flex_1().min_w_0().truncate().child(e.shown(extensions).to_string()))
                        .when(is_dir, |d| d.child(Icon::new(IconName::ChevronRight).size_3().text_color(muted)))
                        .on_click(move |_, window, cx| {
                            let _ = pane.update(cx, |p, cx| {
                                if is_dir {
                                    p.navigate(path.clone(), window, cx);
                                } else {
                                    p.navigate_to_item(dir.clone(), name.clone(), window, cx);
                                }
                            });
                        })
                        .into_any_element(),
                )
            })
            .collect()
    }
}

fn path_of(dir: &Path, e: &Entry) -> PathBuf {
    e.full().cloned().unwrap_or_else(|| dir.join(&e.name))
}

impl Render for ParentColumns {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        // Fit parent columns to the actual pane slot width (not the whole
        // window) so the active folder list is never pushed off-screen in
        // dual-pane or preview layouts.
        let measured = self.slot_width.get();
        let avail = if measured > 0. { measured } else { f32::from(window.viewport_size().width) };
        let fit = visible_parent_cols(avail / crate::ui::scale());
        let from = self.cols.len().saturating_sub(fit);
        h_flex().h_full().flex_shrink_0().items_start().children((from..self.cols.len()).map(|ix| {
            let col = &self.cols[ix];
            div()
                .w(crate::ui::s(COL_W))
                .h_full()
                .flex_shrink_0()
                .border_r_1()
                .border_color(border)
                .text_size(crate::ui::s(crate::pane::LIST_TEXT))
                .child(
                    uniform_list(
                        ("parent-column", ix),
                        col.items.len(),
                        cx.processor(move |this, range, _, cx| this.rows(ix, range, cx)),
                    )
                    .track_scroll(&col.scroll)
                    .size_full()
                    .p_1(),
                )
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_COLS, chain, visible_parent_cols};
    use std::path::{Path, PathBuf};

    #[test]
    fn parents_come_topmost_first() {
        let c = chain(Path::new("/a/b/c"));
        let want = [("/", "/a"), ("/a", "/a/b"), ("/a/b", "/a/b/c")];
        assert_eq!(c, want.map(|(d, o)| (PathBuf::from(d), PathBuf::from(o))).to_vec());
        assert_eq!(chain(Path::new("/1/2/3/4/5/6")).len(), MAX_COLS);
        assert!(chain(Path::new(crate::trash::URI)).is_empty());
    }

    #[test]
    fn visible_parent_cols_keeps_room_for_active_list() {
        assert_eq!(visible_parent_cols(330.), 0);
        assert_eq!(visible_parent_cols(439.), 0);
        assert_eq!(visible_parent_cols(440.), 1);
        assert_eq!(visible_parent_cols(490.), 1);
        assert_eq!(visible_parent_cols(700.), 2);
        assert_eq!(visible_parent_cols(1200.), MAX_COLS);
    }
}
