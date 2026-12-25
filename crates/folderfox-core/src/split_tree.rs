//! Dynamic Split Tree with min-size enforcement, directional focus, and legacy
//! dual-pane migration (`FEN-031.3`).

use serde::{Deserialize, Serialize};

pub const MIN_PANE_RATIO: f32 = 0.15;
pub const MAX_PANE_RATIO: f32 = 0.85;
/// Splits inside each other. Keeps a saved tree far from the nesting limit of
/// the JSON reader (128), past which the whole session would not load.
pub const MAX_SPLIT_DEPTH: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusDir {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SplitNode {
    Pane { id: u64 },
    Split {
        axis: SplitAxis,
        /// Fraction `[0.15..=0.85]` allocated to `first`.
        ratio: f32,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

impl SplitNode {
    pub fn single(id: u64) -> Self {
        Self::Pane { id }
    }

    /// Migrates a legacy single/dual-pane tab into a [`SplitNode`] tree.
    pub fn from_dual(left_id: u64, right_id: Option<u64>) -> Self {
        match right_id {
            Some(r) => Self::Split {
                axis: SplitAxis::Horizontal,
                ratio: 0.5,
                first: Box::new(Self::Pane { id: left_id }),
                second: Box::new(Self::Pane { id: r }),
            },
            None => Self::Pane { id: left_id },
        }
    }

    /// Splits the leaf `target_id` along `axis`, introducing `new_id` after it.
    pub fn split_pane(&mut self, target_id: u64, new_id: u64, axis: SplitAxis) -> bool {
        self.split_pane_at(target_id, new_id, axis, false)
    }

    /// Like [`Self::split_pane`]; with `before` the new leaf comes first (left
    /// or top). False, with the tree unchanged, when there is no such leaf,
    /// `new_id` is taken or the leaf is [`MAX_SPLIT_DEPTH`] splits deep.
    pub fn split_pane_at(&mut self, target_id: u64, new_id: u64, axis: SplitAxis, before: bool) -> bool {
        !self.contains(new_id) && self.split_leaf(target_id, new_id, axis, before, MAX_SPLIT_DEPTH)
    }

    fn split_leaf(&mut self, target_id: u64, new_id: u64, axis: SplitAxis, before: bool, depth_left: usize) -> bool {
        match self {
            Self::Pane { id } if *id == target_id && depth_left > 0 => {
                let (first, second) = if before { (new_id, target_id) } else { (target_id, new_id) };
                *self = Self::Split {
                    axis,
                    ratio: 0.5,
                    first: Box::new(Self::Pane { id: first }),
                    second: Box::new(Self::Pane { id: second }),
                };
                true
            }
            Self::Pane { .. } => false,
            Self::Split { first, second, .. } => {
                let depth_left = depth_left.saturating_sub(1);
                first.split_leaf(target_id, new_id, axis, before, depth_left)
                    || second.split_leaf(target_id, new_id, axis, before, depth_left)
            }
        }
    }

    pub fn contains(&self, target_id: u64) -> bool {
        match self {
            Self::Pane { id } => *id == target_id,
            Self::Split { first, second, .. } => first.contains(target_id) || second.contains(target_id),
        }
    }

    /// The first leaf in tree order (leftmost / topmost).
    pub fn first_id(&self) -> u64 {
        match self {
            Self::Pane { id } => *id,
            Self::Split { first, .. } => first.first_id(),
        }
    }

    /// The most panes next to each other in any row of the layout.
    pub fn columns(&self) -> usize {
        match self {
            Self::Pane { .. } => 1,
            Self::Split { axis: SplitAxis::Horizontal, first, second, .. } => first.columns() + second.columns(),
            Self::Split { axis: SplitAxis::Vertical, first, second, .. } => first.columns().max(second.columns()),
        }
    }

    /// Removes leaf `target_id`, collapsing its parent `Split` into the sibling.
    pub fn close_pane(&mut self, target_id: u64) -> bool {
        match self {
            Self::Pane { .. } => false,
            Self::Split { first, second, .. } => {
                if matches!(first.as_ref(), Self::Pane { id } if *id == target_id) {
                    *self = second.as_ref().clone();
                    return true;
                }
                if matches!(second.as_ref(), Self::Pane { id } if *id == target_id) {
                    *self = first.as_ref().clone();
                    return true;
                }
                first.close_pane(target_id) || second.close_pane(target_id)
            }
        }
    }

    /// Clamps all split ratios in the tree to `[MIN_PANE_RATIO, MAX_PANE_RATIO]`
    /// so zero-width/zero-height panels can never occur.
    pub fn clamp_ratios(&mut self) {
        if let Self::Split { ratio, first, second, .. } = self {
            *ratio = if ratio.is_nan() { 0.5 } else { ratio.clamp(MIN_PANE_RATIO, MAX_PANE_RATIO) };
            first.clamp_ratios();
            second.clamp_ratios();
        }
    }

    /// Collects all pane IDs in left-to-right / top-to-bottom order.
    pub fn pane_ids(&self, out: &mut Vec<u64>) {
        match self {
            Self::Pane { id } => out.push(*id),
            Self::Split { first, second, .. } => {
                first.pane_ids(out);
                second.pane_ids(out);
            }
        }
    }

    /// Moves focus to the adjacent pane in `dir` (cycles cleanly across leaves).
    pub fn move_focus(&self, active_id: u64, dir: FocusDir) -> u64 {
        let mut ids = Vec::new();
        self.pane_ids(&mut ids);
        let Some(pos) = ids.iter().position(|&id| id == active_id) else {
            return ids.first().copied().unwrap_or(active_id);
        };
        match dir {
            FocusDir::Right | FocusDir::Down => ids[(pos + 1) % ids.len()],
            FocusDir::Left | FocusDir::Up => ids[(pos + ids.len() - 1) % ids.len()],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_clamp_and_directional_focus() {
        let mut tree = SplitNode::from_dual(1, Some(2));
        assert!(tree.split_pane(2, 3, SplitAxis::Vertical));
        let mut ids = Vec::new();
        tree.pane_ids(&mut ids);
        assert_eq!(ids, vec![1, 2, 3]);
        assert_eq!(tree.move_focus(1, FocusDir::Right), 2);
        assert_eq!(tree.move_focus(3, FocusDir::Right), 1);
        assert_eq!(tree.move_focus(1, FocusDir::Left), 3);

        if let SplitNode::Split { ratio, .. } = &mut tree {
            *ratio = 0.01;
        }
        tree.clamp_ratios();
        if let SplitNode::Split { ratio, .. } = tree {
            assert_eq!(ratio, MIN_PANE_RATIO);
        }
    }
    fn ids(tree: &SplitNode) -> Vec<u64> {
        let mut out = Vec::new();
        tree.pane_ids(&mut out);
        out
    }

    #[test]
    fn split_before_or_after_the_target() {
        let mut tree = SplitNode::single(1);
        assert!(tree.split_pane_at(1, 2, SplitAxis::Horizontal, true));
        assert_eq!((ids(&tree), tree.first_id()), (vec![2, 1], 2));
        assert!(tree.split_pane_at(1, 3, SplitAxis::Vertical, false));
        assert_eq!(ids(&tree), [2, 1, 3]);

        let before = tree.clone();
        assert!(!tree.split_pane(9, 4, SplitAxis::Vertical), "no such leaf");
        assert!(!tree.split_pane(1, 3, SplitAxis::Vertical), "the id is taken");
        assert_eq!(tree, before);
    }

    #[test]
    fn closing_each_leaf_collapses_its_split() {
        let mut full = SplitNode::from_dual(1, Some(2));
        full.split_pane(2, 3, SplitAxis::Vertical);
        for (gone, left) in [(1, [2, 3]), (2, [1, 3]), (3, [1, 2])] {
            let mut tree = full.clone();
            assert!(tree.close_pane(gone));
            assert_eq!(ids(&tree), left);
            assert!(!tree.contains(gone) && !tree.close_pane(gone));
        }
        assert!(!SplitNode::single(1).close_pane(1), "the last leaf stays");
    }

    #[test]
    fn columns_count_only_side_by_side_panes() {
        assert_eq!(SplitNode::single(1).columns(), 1);
        let mut tree = SplitNode::from_dual(1, Some(2));
        assert_eq!(tree.columns(), 2);
        tree.split_pane(2, 3, SplitAxis::Vertical);
        assert_eq!(tree.columns(), 2);
        tree.split_pane(3, 4, SplitAxis::Horizontal);
        assert_eq!(tree.columns(), 3);
    }

    #[test]
    fn depth_is_limited_and_the_deepest_tree_survives_json() {
        let mut tree = SplitNode::single(1);
        let mut id = 1;
        while tree.split_pane(id, id + 1, SplitAxis::Horizontal) {
            id += 1;
        }
        assert_eq!(id as usize, MAX_SPLIT_DEPTH + 1);
        let json = serde_json::to_string(&tree).unwrap();
        assert_eq!(serde_json::from_str::<SplitNode>(&json).unwrap(), tree);
    }

    #[test]
    fn split_at_depth_limit_leaves_tree_unchanged() {
        let mut tree = SplitNode::single(1);
        let mut id = 1;
        while tree.split_pane(id, id + 1, SplitAxis::Horizontal) {
            id += 1;
        }
        let snapshot = tree.clone();
        assert!(!tree.split_pane(id, id + 1, SplitAxis::Vertical));
        assert!(!tree.split_pane_at(id, id + 1, SplitAxis::Vertical, true));
        assert_eq!(tree, snapshot);

        let mut small = SplitNode::single(1);
        assert!(!small.split_pane_at(1, 1, SplitAxis::Horizontal, true));
        assert_eq!(small, SplitNode::single(1));
    }

    #[test]
    fn closing_a_nested_leaf_keeps_its_sibling_subtree() {
        let mut tree = SplitNode::from_dual(1, Some(2));
        assert!(tree.split_pane(2, 3, SplitAxis::Vertical));
        assert!(tree.split_pane(3, 4, SplitAxis::Horizontal));
        let snapshot = tree.clone();
        assert!(!tree.close_pane(99));
        assert_eq!(tree, snapshot);

        assert!(tree.close_pane(4));
        assert_eq!(ids(&tree), vec![1, 2, 3]);
        assert_eq!(tree.move_focus(3, FocusDir::Right), 1);
        assert!(tree.close_pane(3));
        assert_eq!(ids(&tree), vec![1, 2]);
        assert!(tree.close_pane(2));
        assert_eq!(tree, SplitNode::single(1));
        assert!(!tree.close_pane(1));
    }

    #[test]
    fn clamp_ratios_fixes_nan_and_out_of_range_nested_splits() {
        let mut tree = SplitNode::single(1);
        assert!(tree.split_pane(1, 2, SplitAxis::Horizontal));
        assert!(tree.split_pane(2, 3, SplitAxis::Vertical));
        assert!(tree.split_pane(3, 4, SplitAxis::Horizontal));
        if let SplitNode::Split { ratio, second, .. } = &mut tree {
            *ratio = 1.5;
            if let SplitNode::Split { ratio: middle, second: right, .. } = second.as_mut() {
                *middle = f32::NAN;
                if let SplitNode::Split { ratio: inner, .. } = right.as_mut() {
                    *inner = -0.2;
                }
            }
        }
        tree.clamp_ratios();
        let SplitNode::Split { ratio, second, .. } = &tree else { unreachable!() };
        assert_eq!(*ratio, MAX_PANE_RATIO);
        let SplitNode::Split { ratio: middle, second: right, .. } = second.as_ref() else { unreachable!() };
        assert_eq!(*middle, 0.5);
        let SplitNode::Split { ratio: inner, .. } = right.as_ref() else { unreachable!() };
        assert_eq!(*inner, MIN_PANE_RATIO);
    }

    #[test]
    fn columns_count_max_for_mixed_nested_rows() {
        let mut tree = SplitNode::from_dual(1, Some(2));
        assert!(tree.split_pane(1, 3, SplitAxis::Vertical));
        assert_eq!(tree.columns(), 2);
        assert!(tree.split_pane(2, 4, SplitAxis::Vertical));
        assert_eq!(tree.columns(), 2);
        assert!(tree.split_pane(4, 5, SplitAxis::Horizontal));
        assert_eq!(tree.columns(), 3);
        assert_eq!(ids(&tree), vec![1, 3, 2, 4, 5]);
        assert_eq!(tree.first_id(), 1);
    }

    #[test]
    fn focus_cycles_through_every_direction_and_recovers_unknown_id() {
        let tree = SplitNode::from_dual(1, Some(2));
        assert_eq!(tree.move_focus(1, FocusDir::Right), 2);
        assert_eq!(tree.move_focus(1, FocusDir::Down), 2);
        assert_eq!(tree.move_focus(2, FocusDir::Right), 1);
        assert_eq!(tree.move_focus(2, FocusDir::Down), 1);
        assert_eq!(tree.move_focus(1, FocusDir::Left), 2);
        assert_eq!(tree.move_focus(1, FocusDir::Up), 2);
        assert_eq!(tree.move_focus(2, FocusDir::Left), 1);
        assert_eq!(tree.move_focus(2, FocusDir::Up), 1);
        assert_eq!(tree.move_focus(99, FocusDir::Left), 1);
        assert_eq!(tree.move_focus(99, FocusDir::Right), 1);
        assert_eq!(SplitNode::single(7).move_focus(7, FocusDir::Right), 7);
        assert_eq!(SplitNode::single(7).move_focus(8, FocusDir::Left), 7);
    }
}
