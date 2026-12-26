//! The panes of one tab. Every tab, also one with a single pane, is a
//! [`SplitLayout`]: a tree of leaves plus the pane shown in each leaf.
//!
//! The fields are private to this module, so the rest of the window cannot
//! break the invariants:
//! - the leaves of `tree` and the keys of `panes` are the same, never empty set;
//! - `active_id` is one of them, `recent` holds only others of them.

use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use folderfox_core::split_tree::{SplitAxis, SplitNode};
use gpui_kit::{App, Entity};

use crate::pane::FilePane;
use crate::session::{SessionLayout, SessionNode, SessionPane};

/// A leaf of the split tree. Never reused within a layout, so an id kept by
/// an old click handler cannot reach another pane.
pub(super) type PaneId = u64;

/// The two panes the commands for a pair (compare, F5/F6) work with: the
/// active one and the "other" one, in tree order.
pub(super) struct PanePair<P> {
    pub(super) left: P,
    pub(super) right: Option<P>,
}

/// Panes of a tab in nested horizontal / vertical splits. Generic over the
/// pane handle so the rules can be tested without a window.
pub(super) struct SplitLayout<P> {
    tree: SplitNode,
    panes: HashMap<PaneId, P>,
    active_id: PaneId,
    /// Panes that were active before `active_id`, the latest one last.
    recent: Vec<PaneId>,
    next_id: PaneId,
    /// Derived from the fields above by `refresh_pair` after every change.
    pair: PanePair<P>,
}

impl<P: Clone> SplitLayout<P> {
    pub(super) fn single(pane: P) -> Self {
        Self {
            tree: SplitNode::single(1),
            panes: HashMap::from([(1, pane.clone())]),
            active_id: 1,
            recent: Vec::new(),
            next_id: 2,
            pair: PanePair { left: pane, right: None },
        }
    }

    /// Two panes side by side; `ratio` is the share of the left one.
    pub(super) fn dual(left: P, right: P, right_active: bool, ratio: f32) -> Self {
        let mut layout = Self::single(left);
        if let Some(id) = layout.split(1, SplitAxis::Horizontal, right, false)
            && right_active
        {
            layout.active_id = id;
        }
        layout.set_dual_ratio(ratio);
        layout.refresh_pair();
        layout
    }

    /// Builds the panes of a saved layout with `open`, in tree order.
    pub(super) fn from_saved(saved: &SessionLayout, mut open: impl FnMut(&SessionPane) -> P) -> Self {
        fn build<P>(node: &SessionNode, panes: &mut Vec<P>, open: &mut impl FnMut(&SessionPane) -> P) -> SplitNode {
            match node {
                SessionNode::Pane(pane) => {
                    panes.push(open(pane));
                    SplitNode::single(panes.len() as PaneId)
                }
                SessionNode::Split { axis, ratio, first, second } => SplitNode::Split {
                    axis: *axis,
                    ratio: *ratio,
                    first: Box::new(build(first, panes, open)),
                    second: Box::new(build(second, panes, open)),
                },
            }
        }
        let mut panes = Vec::new();
        let mut tree = build(&saved.tree, &mut panes, &mut open);
        tree.clamp_ratios();
        // A tree has at least one leaf; an index out of range opens the last.
        let active = saved.active.min(panes.len() - 1);
        let pair = PanePair { left: panes[active].clone(), right: None };
        let next_id = panes.len() as PaneId + 1;
        let mut layout = Self {
            tree,
            panes: (1..).zip(panes).collect(),
            active_id: active as PaneId + 1,
            recent: Vec::new(),
            next_id,
            pair,
        };
        layout.refresh_pair();
        layout
    }

    pub(super) fn to_saved(&self, save: impl Fn(&P) -> SessionPane) -> SessionLayout {
        fn walk(node: &SplitNode, save: &dyn Fn(PaneId) -> SessionPane) -> SessionNode {
            match node {
                SplitNode::Pane { id } => SessionNode::Pane(save(*id)),
                SplitNode::Split { axis, ratio, first, second } => SessionNode::Split {
                    axis: *axis,
                    ratio: *ratio,
                    first: Box::new(walk(first, save)),
                    second: Box::new(walk(second, save)),
                },
            }
        }
        SessionLayout {
            tree: walk(&self.tree, &|id| save(&self.panes[&id])),
            active: self.ids().iter().position(|&id| id == self.active_id).unwrap_or(0),
        }
    }

    pub(super) fn tree(&self) -> &SplitNode {
        &self.tree
    }

    pub(super) fn get(&self, id: PaneId) -> Option<&P> {
        self.panes.get(&id)
    }

    /// Pane ids in tree order (left to right, top to bottom).
    pub(super) fn ids(&self) -> Vec<PaneId> {
        let mut ids = Vec::new();
        self.tree.pane_ids(&mut ids);
        ids
    }

    /// The panes in tree order.
    pub(super) fn all_panes(&self) -> Vec<&P> {
        self.ids().iter().map(|id| &self.panes[id]).collect()
    }

    pub(super) fn is_split(&self) -> bool {
        self.panes.len() > 1
    }

    /// Lists next to each other, for the width the window needs.
    pub(super) fn columns(&self) -> usize {
        self.tree.columns()
    }

    pub(super) fn active_id(&self) -> PaneId {
        self.active_id
    }

    pub(super) fn active(&self) -> &P {
        &self.panes[&self.active_id]
    }

    /// The first pane in tree order.
    pub(super) fn first(&self) -> &P {
        &self.panes[&self.tree.first_id()]
    }

    /// Whether the active pane is not the first one: the right side in dual
    /// mode and with tabs on each side.
    pub(super) fn right_active(&self) -> bool {
        self.active_id != self.tree.first_id()
    }

    /// The "other" pane (target of F5/F6): see `split_other`.
    pub(super) fn inactive(&self) -> Option<&P> {
        self.panes.get(&self.inactive_id()?)
    }

    fn inactive_id(&self) -> Option<PaneId> {
        split_other(&self.ids(), &self.recent, self.active_id)
    }

    pub(super) fn find(&self, is_it: impl Fn(&P) -> bool) -> Option<PaneId> {
        self.panes.iter().find(|(_, p)| is_it(p)).map(|(&id, _)| id)
    }

    /// Makes `id` the active pane. False when it is already or is not here.
    pub(super) fn set_active(&mut self, id: PaneId) -> bool {
        if self.active_id == id || !self.panes.contains_key(&id) {
            return false;
        }
        self.recent = split_recent(&self.recent, self.active_id, id);
        self.active_id = id;
        self.refresh_pair();
        true
    }

    /// Goes to the next (previous) pane in tree order, around the end.
    pub(super) fn next(&mut self, forward: bool) -> bool {
        use folderfox_core::split_tree::FocusDir;
        let dir = if forward { FocusDir::Right } else { FocusDir::Left };
        self.set_active(self.tree.move_focus(self.active_id, dir))
    }

    /// Puts `pane` next to the leaf `target`, before it when `first_side`.
    /// The active pane stays. `None` when there is no such leaf or the tree
    /// is as deep as it may get.
    pub(super) fn split(&mut self, target: PaneId, axis: SplitAxis, pane: P, first_side: bool) -> Option<PaneId> {
        let id = self.next_id;
        if !self.tree.split_pane_at(target, id, axis, first_side) {
            return None;
        }
        self.next_id += 1;
        self.panes.insert(id, pane);
        self.refresh_pair();
        Some(id)
    }

    /// Removes a pane; when it was the active one, the "other" one takes
    /// over. The last pane stays.
    pub(super) fn close(&mut self, id: PaneId) -> bool {
        let next = split_other(&self.ids(), &self.recent, id);
        if !self.tree.close_pane(id) {
            return false;
        }
        self.panes.remove(&id);
        if self.active_id == id
            && let Some(next) = next
        {
            self.active_id = next;
        }
        let active = self.active_id;
        self.recent.retain(|&r| r != id && r != active);
        self.refresh_pair();
        true
    }

    /// Back to one pane: the first one, as dual mode always did.
    pub(super) fn keep_first(&mut self) {
        let id = self.tree.first_id();
        let first = self.panes[&id].clone();
        self.tree = SplitNode::single(id);
        self.panes.clear();
        self.panes.insert(id, first);
        self.active_id = id;
        self.recent.clear();
        self.refresh_pair();
    }

    /// The active and the "other" pane change places. The active place stays
    /// active, so it now shows what the other one did.
    pub(super) fn swap(&mut self) -> bool {
        let Some(other) = self.inactive_id() else { return false };
        let (a, b) = (self.active().clone(), self.panes[&other].clone());
        self.panes.insert(self.active_id, b);
        self.panes.insert(other, a);
        self.refresh_pair();
        true
    }

    /// Share of the left pane when the tab is just two panes side by side.
    pub(super) fn dual_ratio(&self) -> Option<f32> {
        match &self.tree {
            SplitNode::Split { axis: SplitAxis::Horizontal, ratio, .. } if self.panes.len() == 2 => Some(*ratio),
            _ => None,
        }
    }

    /// Sets that share; other layouts keep theirs.
    pub(super) fn set_dual_ratio(&mut self, share: f32) {
        if self.dual_ratio().is_some()
            && let SplitNode::Split { ratio, .. } = &mut self.tree
        {
            *ratio = share;
            self.tree.clamp_ratios();
        }
    }

    fn refresh_pair(&mut self) {
        let other = self.inactive_id();
        let mut pair = self.ids().into_iter().filter(|&id| id == self.active_id || Some(id) == other);
        let left = pair.next().unwrap_or(self.active_id);
        let right = pair.next().map(|id| self.panes[&id].clone());
        self.pair = PanePair { left: self.panes[&left].clone(), right };
    }
}

/// History of active panes after going from `from` to `to`.
fn split_recent(recent: &[PaneId], from: PaneId, to: PaneId) -> Vec<PaneId> {
    recent.iter().copied().filter(|&id| id != from && id != to).chain([from]).collect()
}

/// The pane next to work with `active`: the one that was active last, else
/// the next one in tree order (the one before for the last pane).
fn split_other(ids: &[PaneId], recent: &[PaneId], active: PaneId) -> Option<PaneId> {
    if let Some(&id) = recent.iter().rev().find(|&&id| id != active && ids.contains(&id)) {
        return Some(id);
    }
    let Some(pos) = ids.iter().position(|&id| id == active) else { return ids.first().copied() };
    ids.get(pos + 1).or_else(|| ids.get(pos.checked_sub(1)?)).copied()
}

/// One tab: its panes and what the user set for the tab itself.
pub(super) struct TabPanes {
    pub(super) layout: SplitLayout<Entity<FilePane>>,
    pub(super) pinned: bool,
    pub(super) custom_title: Option<String>,
}

/// Read-only `tab.left` / `tab.right` for the command and sidebar modules.
/// There is no `DerefMut`: panes change through `layout` only.
impl Deref for TabPanes {
    type Target = PanePair<Entity<FilePane>>;

    fn deref(&self) -> &Self::Target {
        &self.layout.pair
    }
}

impl TabPanes {
    pub(super) fn new(layout: SplitLayout<Entity<FilePane>>) -> Self {
        Self { layout, pinned: false, custom_title: None }
    }

    pub(super) fn active(&self) -> &Entity<FilePane> {
        self.layout.active()
    }

    pub(super) fn inactive(&self) -> Option<&Entity<FilePane>> {
        self.layout.inactive()
    }

    pub(super) fn saved_layout(&self, cx: &App) -> SessionLayout {
        self.layout.to_saved(|p| {
            let p = p.read(cx);
            SessionPane { path: p.path.clone(), back: p.back_history(), forward: p.forward_history() }
        })
    }

    pub(super) fn display_title(&self, cx: &App) -> String {
        if let Some(custom) = self.custom_title.as_deref().filter(|s| !s.trim().is_empty()) {
            return custom.to_string();
        }
        self.layout.all_panes().iter().map(|p| p.read(cx).title()).collect::<Vec<_>>().join(" | ")
    }

    /// Raw folder path used to disambiguate duplicate automatic tab titles.
    /// Custom titles, searches and multi-pane summaries keep their title untouched.
    pub(super) fn disambiguation_path(&self, cx: &App) -> Option<PathBuf> {
        if self.custom_title.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            return None;
        }
        let panes = self.layout.all_panes();
        let [pane] = panes.as_slice() else { return None };
        let pane = pane.read(cx);
        (!pane.is_search()).then(|| pane.path.clone())
    }
}

/// Path components split for both Unix and Windows syntax, so tests and
/// disambiguation behave the same on either platform.
fn path_name_segments(path: &Path) -> Vec<String> {
    path.to_string_lossy()
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn parent_prefix(parents: &[String], depth: usize) -> String {
    if parents.is_empty() {
        return "/".to_string();
    }
    let start = parents.len().saturating_sub(depth);
    let mut out = parents[start..].join("/");
    out.push('/');
    out
}

/// Disambiguates tabs that share the same folder basename.
///
/// The result is aligned with `base_titles`: each item is `(prefix, title)`
/// where `prefix` is the shortest distinguishing parent path ending in `/`
/// (for example `Some("fox/")` with `"src"`), or `None` for unique tabs.
/// Pass `None` in `raw_paths` for custom titles, search tabs or non-folder
/// titles so they are never overridden or used to split duplicates.
pub(super) fn disambiguated_tab_titles(
    raw_paths: &[Option<&Path>],
    base_titles: &[String],
) -> Vec<(Option<String>, String)> {
    let mut out: Vec<(Option<String>, String)> =
        base_titles.iter().map(|title| (None, title.clone())).collect();
    // Parents in natural order (root..immediate parent) for each eligible tab.
    let mut parents: Vec<Option<Vec<String>>> = vec![None; base_titles.len()];
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, title) in base_titles.iter().enumerate() {
        let Some(path) = raw_paths.get(i).and_then(|path| *path) else { continue };
        let segments = path_name_segments(path);
        let Some((last, parent_segments)) = segments.split_last() else { continue };
        // Only plain folder titles are disambiguated: custom titles and
        // multi-pane summaries differ from the path basename.
        if last != title {
            continue;
        }
        parents[i] = Some(parent_segments.to_vec());
        groups.entry(title.clone()).or_default().push(i);
    }
    for members in groups.values().filter(|members| members.len() >= 2) {
        // Deduplicate identical parent lists so `/a/src`, `/a/src`, `/b/src`
        // still disambiguate to `a/src`, `a/src`, `b/src`.
        let distinct_parents: Vec<Option<&[String]>> = {
            let mut uniq: Vec<Option<&[String]>> = Vec::new();
            for &i in members {
                let p = parents[i].as_deref();
                if !uniq.iter().any(|u| *u == p) {
                    uniq.push(p);
                }
            }
            uniq
        };
        if distinct_parents.len() < 2 {
            continue;
        }
        let max_depth = distinct_parents
            .iter()
            .filter_map(|p| p.map(|v| v.len()))
            .max()
            .unwrap_or(0)
            .max(1);
        for depth in 1..=max_depth {
            let distinct_candidates: Vec<String> = distinct_parents
                .iter()
                .map(|p| p.map_or_else(|| "/".to_string(), |segs| parent_prefix(segs, depth)))
                .collect();
            let unique = distinct_candidates.iter().enumerate().all(|(a, candidate)| {
                distinct_candidates.iter().skip(a + 1).all(|other| other != candidate)
            });
            if unique {
                for &i in members {
                    let prefix = parents[i]
                        .as_deref()
                        .map_or_else(|| "/".to_string(), |segs| parent_prefix(segs, depth));
                    out[i].0 = Some(prefix);
                }
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    type Layout = SplitLayout<&'static str>;

    /// `a | (b / c)`, `c` was opened last and is active.
    fn three() -> Layout {
        let mut l = Layout::dual("a", "b", true, 0.5);
        let c = l.split(l.active_id(), SplitAxis::Vertical, "c", false).unwrap();
        assert!(l.set_active(c));
        l
    }

    #[track_caller]
    fn check(l: &Layout, panes: &[&str], active: &str, other: Option<&str>) {
        let ids = l.ids();
        assert_eq!(l.all_panes().into_iter().copied().collect::<Vec<_>>(), panes);
        assert_eq!((*l.active(), l.inactive().copied()), (active, other));
        assert_eq!(l.panes.len(), ids.len(), "a pane without a leaf");
        assert!(ids.contains(&l.active_id) && l.recent.iter().all(|id| *id != l.active_id && ids.contains(id)));
        assert!(ids.iter().all(|&id| id < l.next_id));
        // The pair is exactly the active and the other pane, in tree order.
        let at = |p: &str| panes.iter().position(|x| *x == p).unwrap();
        let mut pair = vec![active];
        pair.extend(other);
        pair.sort_by_key(|p| at(p));
        assert_eq!([Some(l.pair.left), l.pair.right].into_iter().flatten().collect::<Vec<_>>(), pair);
    }

    #[test]
    fn the_other_pane_is_the_last_active_one_else_a_neighbour() {
        let ids = [1, 3, 2, 4];
        assert_eq!(split_other(&ids, &[], 1), Some(3), "the next one in tree order");
        assert_eq!(split_other(&ids, &[], 4), Some(2), "the last pane has the one before");
        assert_eq!(split_other(&ids, &[1, 2], 4), Some(2), "the latest one in the history");
        assert_eq!(split_other(&ids, &[1, 9], 4), Some(1), "closed panes do not count");
        assert_eq!(split_other(&[1], &[], 1), None);
        // 1 → 2 → 3 → 2: every pane is there once and never the active one.
        let recent = split_recent(&split_recent(&split_recent(&[], 1, 2), 2, 3), 3, 2);
        assert_eq!(recent, [1, 3]);
    }

    #[test]
    fn one_pane_is_a_tree_of_one_leaf() {
        let mut l = Layout::single("a");
        check(&l, &["a"], "a", None);
        assert!(!l.is_split() && !l.right_active());
        assert!(!l.next(true) && !l.swap() && !l.close(l.active_id()), "nothing to go to, swap or close");
        check(&l, &["a"], "a", None);
    }

    #[test]
    fn closing_any_of_three_panes_leaves_no_trace_of_it() {
        for (gone, left, other) in [("a", ["b", "c"], "b"), ("b", ["a", "c"], "a")] {
            let mut l = three();
            let id = l.find(|p| *p == gone).unwrap();
            assert!(l.close(id));
            check(&l, &left, "c", Some(other));
            assert!(l.get(id).is_none() && !l.set_active(id) && !l.close(id));
        }
        // The active one: the pane active before it takes over.
        let mut l = three();
        l.close(l.active_id());
        check(&l, &["a", "b"], "b", Some("a"));
        l.close(l.active_id());
        check(&l, &["a"], "a", None);
    }

    #[test]
    fn closing_the_first_pane_while_it_is_active() {
        let mut l = three();
        let a = l.find(|p| *p == "a").unwrap();
        l.set_active(a);
        l.close(a);
        check(&l, &["b", "c"], "c", Some("b"));
        assert_eq!(*l.first(), "b");
        // A new pane does not get the id of the closed one.
        let d = l.split(l.active_id(), SplitAxis::Horizontal, "d", true).unwrap();
        assert_ne!(d, a);
        check(&l, &["b", "d", "c"], "c", Some("b"));
    }

    #[test]
    fn next_goes_round_all_panes() {
        let mut l = three();
        let mut seen = Vec::new();
        for _ in 0..3 {
            l.next(true);
            seen.push(*l.active());
        }
        assert_eq!(seen, ["a", "b", "c"]);
        l.next(false);
        check(&l, &["a", "b", "c"], "b", Some("c"));
    }

    #[test]
    fn swap_exchanges_the_active_and_the_other_pane() {
        // Two panes: the active side stays, as in dual mode before.
        let mut l = Layout::dual("a", "b", false, 0.5);
        assert!(l.swap());
        check(&l, &["b", "a"], "b", Some("a"));
        // Three: only the two change places, twice is back.
        let mut l = three();
        l.swap();
        check(&l, &["a", "c", "b"], "b", Some("c"));
        l.swap();
        check(&l, &["a", "b", "c"], "c", Some("b"));
    }

    #[test]
    fn back_to_one_pane_keeps_the_first() {
        let mut l = three();
        l.keep_first();
        check(&l, &["a"], "a", None);
        assert_eq!(l.split(l.active_id(), SplitAxis::Horizontal, "d", false), Some(4));
    }

    #[test]
    fn the_dual_ratio_is_only_for_two_panes_side_by_side() {
        let mut l = Layout::dual("a", "b", false, 0.3);
        assert_eq!(l.dual_ratio(), Some(0.3));
        l.set_dual_ratio(0.01);
        assert_eq!(l.dual_ratio(), Some(folderfox_core::split_tree::MIN_PANE_RATIO));
        let mut l = three();
        let before = l.tree().clone();
        l.set_dual_ratio(0.3);
        assert_eq!((l.dual_ratio(), l.tree()), (None, &before));
    }

    #[test]
    fn saved_layout_roundtrip() {
        let save = |p: &&'static str| SessionPane { path: (*p).into(), ..Default::default() };
        let names = ["a", "b", "c"];
        let open = |p: &SessionPane| *names.iter().find(|n| p.path == std::path::Path::new(n)).unwrap();
        let mut l = three();
        l.set_active(2);
        let saved = l.to_saved(save);
        assert_eq!(saved.active, 1);
        let mut back = Layout::from_saved(&saved, open);
        check(&back, &names, "b", Some("c"));
        assert_eq!(back.to_saved(save), saved);
        assert!(back.split(back.active_id(), SplitAxis::Vertical, "d", false).is_some());
        check(&back, &["a", "b", "d", "c"], "b", Some("d"));
        // An index a hand-edited file got wrong.
        let back = Layout::from_saved(&SessionLayout { active: 99, ..saved }, open);
        check(&back, &names, "c", Some("b"));
    }

    fn titles(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| (*s).to_string()).collect()
    }

    fn expect(items: &[(Option<&str>, &str)]) -> Vec<(Option<String>, String)> {
        items
            .iter()
            .map(|(prefix, title)| (prefix.map(str::to_string), (*title).to_string()))
            .collect()
    }

    #[test]
    fn unique_tabs_keep_their_title_without_prefix() {
        let raw = [Some(Path::new("/a/src")), Some(Path::new("/b/docs")), None];
        let base = titles(&["src", "docs", "Мой проект"]);
        assert_eq!(disambiguated_tab_titles(&raw, &base), expect(&[(None, "src"), (None, "docs"), (None, "Мой проект")]));
    }

    #[test]
    fn two_tabs_with_same_basename_get_shortest_parent_prefix() {
        let raw = [Some(Path::new("/a/fox/src")), Some(Path::new("/b/core/src"))];
        let base = titles(&["src", "src"]);
        assert_eq!(
            disambiguated_tab_titles(&raw, &base),
            expect(&[(Some("fox/"), "src"), (Some("core/"), "src")])
        );
        // A third tab with another basename stays untouched.
        let raw = [
            Some(Path::new("/a/fox/src")),
            Some(Path::new("/b/core/src")),
            Some(Path::new("/c/other")),
        ];
        let base = titles(&["src", "src", "other"]);
        assert_eq!(
            disambiguated_tab_titles(&raw, &base),
            expect(&[(Some("fox/"), "src"), (Some("core/"), "src"), (None, "other")])
        );
    }

    #[test]
    fn deeper_duplicates_extend_prefix_until_unique() {
        let raw = [Some(Path::new("/a/x/src")), Some(Path::new("/b/x/src"))];
        let base = titles(&["src", "src"]);
        assert_eq!(
            disambiguated_tab_titles(&raw, &base),
            expect(&[(Some("a/x/"), "src"), (Some("b/x/"), "src")])
        );
        let raw = [
            Some(Path::new("/home/me/a/x/src")),
            Some(Path::new("/mnt/b/x/src")),
        ];
        assert_eq!(
            disambiguated_tab_titles(&raw, &base),
            expect(&[(Some("a/x/"), "src"), (Some("b/x/"), "src")])
        );
    }

    #[test]
    fn windows_and_unix_paths_disambiguate_the_same_way() {
        let raw = [
            Some(Path::new(r"C:\Users\me\fox\src")),
            Some(Path::new(r"D:\work\core\src")),
        ];
        let base = titles(&["src", "src"]);
        assert_eq!(
            disambiguated_tab_titles(&raw, &base),
            expect(&[(Some("fox/"), "src"), (Some("core/"), "src")])
        );
        let raw = [
            Some(Path::new(r"C:\work\x\src")),
            Some(Path::new(r"D:\work\y\src")),
        ];
        assert_eq!(
            disambiguated_tab_titles(&raw, &base),
            expect(&[(Some("x/"), "src"), (Some("y/"), "src")])
        );
    }

    #[test]
    fn custom_titles_are_never_overridden_or_split() {
        let raw = [
            Some(Path::new("/a/src")),
            Some(Path::new("/b/src")),
            Some(Path::new("/c/src")),
        ];
        let base = titles(&["src", "src", "Свой заголовок"]);
        assert_eq!(
            disambiguated_tab_titles(&raw, &base),
            expect(&[(Some("a/"), "src"), (Some("b/"), "src"), (None, "Свой заголовок")])
        );
        // Empty/None raw path is left alone even when titles collide.
        let raw = [Some(Path::new("/a/src")), None];
        let base = titles(&["src", "src"]);
        assert_eq!(
            disambiguated_tab_titles(&raw, &base),
            expect(&[(None, "src"), (None, "src")])
        );
    }

    #[test]
    fn identical_paths_keep_their_plain_titles() {
        let raw = [Some(Path::new("/a/src")), Some(Path::new("/a/src"))];
        let base = titles(&["src", "src"]);
        assert_eq!(
            disambiguated_tab_titles(&raw, &base),
            expect(&[(None, "src"), (None, "src")])
        );
    }
}
