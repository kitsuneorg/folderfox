//! Dynamic Split Tree with min-size enforcement, directional focus, and legacy
//! dual-pane migration (`FEN-031.3`).

use serde::{Deserialize, Serialize};

pub const MIN_PANE_RATIO: f32 = 0.15;
pub const MAX_PANE_RATIO: f32 = 0.85;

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

    /// Splits the leaf `target_id` along `axis`, introducing `new_id`.
    pub fn split_pane(&mut self, target_id: u64, new_id: u64, axis: SplitAxis) -> bool {
        match self {
            Self::Pane { id } if *id == target_id => {
                *self = Self::Split {
                    axis,
                    ratio: 0.5,
                    first: Box::new(Self::Pane { id: target_id }),
                    second: Box::new(Self::Pane { id: new_id }),
                };
                true
            }
            Self::Pane { .. } => false,
            Self::Split { first, second, .. } => {
                first.split_pane(target_id, new_id, axis)
                    || second.split_pane(target_id, new_id, axis)
            }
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
            *ratio = ratio.clamp(MIN_PANE_RATIO, MAX_PANE_RATIO);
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
}
