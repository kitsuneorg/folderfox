//! Group pinned folders in sidebar order without scanning every group per pin.
use crate::session::PinGroup;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// Match util::path_eq, including non-UTF-8 paths on Unix.
#[cfg(not(windows))]
fn key(path: &Path) -> &Path {
    path
}

#[cfg(windows)]
fn key(path: &Path) -> String {
    crate::util::path_key(path)
}

pub(super) fn partition(pins: &[PathBuf], groups: &[PinGroup]) -> (Vec<PathBuf>, Vec<Vec<PathBuf>>) {
    let mut grouped = vec![Vec::new(); groups.len()];
    if groups.is_empty() || pins.is_empty() {
        return (pins.to_vec(), grouped);
    }

    let mut memberships = HashMap::new();
    for (index, group) in groups.iter().enumerate() {
        for path in &group.paths {
            let indices = memberships.entry(key(path)).or_insert_with(Vec::new);
            // A repeated entry in one group still matches only once.
            if indices.last() != Some(&index) {
                indices.push(index);
            }
        }
    }

    let mut ungrouped = Vec::new();
    for pin in pins {
        if let Some(indices) = memberships.get(&key(pin)) {
            for &index in indices {
                grouped[index].push(pin.clone());
            }
        } else {
            ungrouped.push(pin.clone());
        }
    }
    (ungrouped, grouped)
}

/// Moves `from` to the position of `to` within `pins`, preserving pin-group membership.
/// Returns `true` if `pins` was modified.
pub(super) fn reorder(pins: &mut Vec<PathBuf>, from: &Path, to: &Path) -> bool {
    if crate::util::path_eq(from, to) {
        return false;
    }
    let Some(from_ix) = pins.iter().position(|p| crate::util::path_eq(p, from)) else {
        return false;
    };
    let Some(to_ix) = pins.iter().position(|p| crate::util::path_eq(p, to)) else {
        return false;
    };
    let item = pins.remove(from_ix);
    pins.insert(to_ix, item);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(paths: &[&str]) -> PinGroup {
        PinGroup {
            paths: paths.iter().map(PathBuf::from).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn preserves_pin_order_duplicates_and_overlapping_groups() {
        let pins = group(&["c", "x", "a", "b", "x", "c"]).paths;
        let groups = [group(&["b", "c", "b", "missing"]), group(&[]), group(&["a", "b"])];
        let (loose, grouped) = partition(&pins, &groups);
        assert_eq!(loose, group(&["x", "x"]).paths);
        assert_eq!(
            grouped,
            [group(&["c", "b", "c"]).paths, vec![], group(&["a", "b"]).paths]
        );
        assert_eq!(partition(&pins, &[]), (pins, vec![]));
        assert_eq!(partition(&[], &groups), (vec![], vec![vec![]; 3]));
    }

    #[test]
    fn matches_platform_equality() {
        let paths = group(&["Ä", "ä", "dir/./file", "dir/file", "dir//file"]).paths;
        #[cfg(unix)]
        let paths = {
            use std::os::unix::ffi::OsStringExt;
            let mut paths = paths;
            for byte in [0x80, 0x81] {
                paths.push(std::ffi::OsString::from_vec(vec![byte]).into());
            }
            paths
        };
        for path in &paths {
            let mut g = PinGroup::default();
            g.paths.push(path.clone());
            let (loose, grouped) = partition(&paths, &[g]);
            let (yes, no): (Vec<_>, Vec<_>) = paths.iter().cloned().partition(|p| crate::util::path_eq(path, p));
            assert_eq!(loose, no);
            assert_eq!(grouped, [yes]);
        }
    }

    #[test]
    fn reorder_moves_pins_and_preserves_group_membership() {
        let mut pins = group(&["a", "b", "c", "d"]).paths;
        let groups = [group(&["b", "d"])];
        assert!(reorder(&mut pins, Path::new("a"), Path::new("c")));
        assert_eq!(pins, group(&["b", "c", "a", "d"]).paths);
        assert!(reorder(&mut pins, Path::new("d"), Path::new("b")));
        assert_eq!(pins, group(&["d", "b", "c", "a"]).paths);
        let (loose, grouped) = partition(&pins, &groups);
        assert_eq!(loose, group(&["c", "a"]).paths);
        assert_eq!(grouped, [group(&["d", "b"]).paths]);

        assert!(!reorder(&mut pins, Path::new("b"), Path::new("b")));
        assert!(!reorder(&mut pins, Path::new("missing"), Path::new("a")));
    }
}
