//! Per-folder layout memory (view zoom/mode, sort column/direction, grouping).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderLayout {
    /// Zoom level position (0.0..=ZOOM_MAX, 0.5 wheel steps) or None to use global default.
    pub zoom: Option<f32>,
    /// View mode override ("table", "tiles", "icons", "columns", "compact").
    pub view: Option<String>,
    /// Sort column ("name", "ext", "size", "modified", "tags").
    pub sort_by: Option<String>,
    /// Ascending sort order.
    pub sort_asc: Option<bool>,
    /// Grouping ("none", "kind", "date", "size", "letter").
    pub group: Option<String>,
    /// When true, descendant folders without an explicit layout inherit this one.
    #[serde(default)]
    pub inherit_children: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutStore {
    /// When true, each folder remembers its own view/sort/group.
    pub per_folder: bool,
    /// Automatically group Downloads folders by Date like Windows Explorer.
    pub auto_group_downloads: bool,
    /// Normalized folder path -> saved layout.
    pub folders: BTreeMap<String, FolderLayout>,
}

impl Default for LayoutStore {
    fn default() -> Self {
        Self {
            per_folder: true,
            auto_group_downloads: true,
            folders: BTreeMap::new(),
        }
    }
}

impl LayoutStore {
    pub fn key(dir: &Path) -> String {
        let s = dir.to_string_lossy();
        let trimmed = s.trim_end_matches(['\\', '/']);
        let normalized = if trimmed.is_empty() && s.starts_with('/') {
            "/"
        } else {
            trimmed
        };
        if cfg!(windows) {
            normalized.to_lowercase()
        } else {
            normalized.to_string()
        }
    }

    pub fn get(&self, dir: &Path) -> Option<FolderLayout> {
        self.get_effective(dir)
    }

    /// Resolves the layout for `dir`: explicit override, then Downloads default,
    /// then the nearest ancestor with `inherit_children == true`.
    pub fn get_effective(&self, dir: &Path) -> Option<FolderLayout> {
        if let Some(saved) = self.folders.get(&Self::key(dir)) {
            return Some(saved.clone());
        }
        if self.auto_group_downloads && is_downloads_dir(dir) {
            return Some(FolderLayout {
                sort_by: Some("modified".into()),
                sort_asc: Some(false),
                group: Some("date".into()),
                ..FolderLayout::default()
            });
        }
        for ancestor in dir.ancestors().skip(1) {
            if let Some(saved) = self.folders.get(&Self::key(ancestor))
                && saved.inherit_children
            {
                let mut inherited = saved.clone();
                inherited.inherit_children = false;
                return Some(inherited);
            }
        }
        None
    }

    /// Saves `layout` on `root` with `inherit_children = true` and removes
    /// explicit overrides for existing descendant folders under `root`.
    pub fn apply_to_existing_subfolders(&mut self, root: &Path, mut layout: FolderLayout) {
        if !self.per_folder {
            return;
        }
        let root_key = Self::key(root);
        self.folders.retain(|k, _| !is_descendant_key(&root_key, k));
        layout.inherit_children = true;
        self.set(root, layout);
    }

    /// Turns automatic date grouping on or off. Off also drops date
    /// grouping saved for single folders, so no folder shows date groups.
    pub fn set_date_grouping(&mut self, on: bool) {
        self.auto_group_downloads = on;
        if !on {
            for layout in self.folders.values_mut() {
                if layout.group.as_deref() == Some("date") {
                    layout.group = None;
                }
            }
        }
    }

    pub fn set(&mut self, dir: &Path, layout: FolderLayout) {
        if !self.per_folder {
            return;
        }
        // Cap map size to avoid unbounded growth.
        if self.folders.len() >= 2000
            && !self.folders.contains_key(&Self::key(dir))
            && let Some(first) = self.folders.keys().next().cloned()
        {
            self.folders.remove(&first);
        }
        self.folders.insert(Self::key(dir), layout);
    }
}

fn is_descendant_key(root_key: &str, candidate_key: &str) -> bool {
    if root_key.is_empty() {
        return false;
    }
    if root_key == "/" {
        return candidate_key.starts_with('/') && candidate_key != "/";
    }
    let Some(rest) = candidate_key.strip_prefix(root_key) else {
        return false;
    };
    rest.starts_with('/') || rest.starts_with('\\')
}

fn is_downloads_dir(dir: &Path) -> bool {
    let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.eq_ignore_ascii_case("downloads") || name.eq_ignore_ascii_case("загрузки")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_defaults_to_date_grouping() {
        let store = LayoutStore::default();
        let dl = store.get(Path::new("/home/u/Downloads")).unwrap();
        assert_eq!(dl.group.as_deref(), Some("date"));
        assert_eq!(dl.sort_asc, Some(false));
    }

    #[test]
    fn explicit_layout_overrides_default() {
        let mut store = LayoutStore::default();
        let dir = Path::new("/home/u/Downloads");
        store.set(dir, FolderLayout { group: Some("none".into()), ..Default::default() });
        assert_eq!(store.get(dir).unwrap().group.as_deref(), Some("none"));
    }

    #[test]
    fn inherits_from_parent_and_grandparent() {
        let mut store = LayoutStore::default();
        store.set(
            Path::new("/home/u/work"),
            FolderLayout {
                view: Some("icons".into()),
                sort_by: Some("size".into()),
                inherit_children: true,
                ..Default::default()
            },
        );
        let child = store.get(Path::new("/home/u/work/proj")).unwrap();
        assert_eq!(child.view.as_deref(), Some("icons"));
        assert_eq!(child.sort_by.as_deref(), Some("size"));
        assert!(!child.inherit_children);

        let grand = store.get(Path::new("/home/u/work/proj/src")).unwrap();
        assert_eq!(grand.view.as_deref(), Some("icons"));
        assert!(!grand.inherit_children);
    }

    #[test]
    fn non_inheriting_parent_does_not_apply_to_children() {
        let mut store = LayoutStore::default();
        store.set(
            Path::new("/home/u/work"),
            FolderLayout {
                view: Some("tiles".into()),
                inherit_children: false,
                ..Default::default()
            },
        );
        assert!(store.get(Path::new("/home/u/work/proj")).is_none());
    }

    #[test]
    fn nearest_inheriting_ancestor_and_explicit_child_win() {
        let mut store = LayoutStore::default();
        store.set(
            Path::new("/home/u/work"),
            FolderLayout {
                view: Some("icons".into()),
                inherit_children: true,
                ..Default::default()
            },
        );
        store.set(
            Path::new("/home/u/work/mid"),
            FolderLayout {
                view: Some("compact".into()),
                inherit_children: true,
                ..Default::default()
            },
        );
        store.set(
            Path::new("/home/u/work/mid/leaf"),
            FolderLayout {
                view: Some("table".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            store.get(Path::new("/home/u/work/other")).unwrap().view.as_deref(),
            Some("icons")
        );
        assert_eq!(
            store.get(Path::new("/home/u/work/mid/sub")).unwrap().view.as_deref(),
            Some("compact")
        );
        assert_eq!(
            store.get(Path::new("/home/u/work/mid/leaf")).unwrap().view.as_deref(),
            Some("table")
        );
    }

    #[test]
    fn downloads_default_is_preserved_over_inheriting_ancestor() {
        let mut store = LayoutStore::default();
        store.set(
            Path::new("/home/u"),
            FolderLayout {
                view: Some("icons".into()),
                group: Some("none".into()),
                inherit_children: true,
                ..Default::default()
            },
        );
        let dl = store.get(Path::new("/home/u/Downloads")).unwrap();
        assert_eq!(dl.group.as_deref(), Some("date"));
        assert_eq!(dl.sort_asc, Some(false));
    }

    #[test]
    fn apply_to_existing_subfolders_clears_only_descendants() {
        let mut store = LayoutStore::default();
        store.set(
            Path::new("/home/u/work/a"),
            FolderLayout {
                view: Some("table".into()),
                ..Default::default()
            },
        );
        store.set(
            Path::new("/home/u/work/a/b"),
            FolderLayout {
                view: Some("compact".into()),
                ..Default::default()
            },
        );
        store.set(
            Path::new("/home/u/workspace/c"),
            FolderLayout {
                view: Some("tiles".into()),
                ..Default::default()
            },
        );

        store.apply_to_existing_subfolders(
            Path::new("/home/u/work"),
            FolderLayout {
                view: Some("icons".into()),
                sort_by: Some("name".into()),
                ..Default::default()
            },
        );

        assert!(store.folders.get("/home/u/work").unwrap().inherit_children);
        assert!(!store.folders.contains_key("/home/u/work/a"));
        assert!(!store.folders.contains_key("/home/u/work/a/b"));
        assert_eq!(
            store.get(Path::new("/home/u/work/a/b")).unwrap().view.as_deref(),
            Some("icons")
        );
        assert_eq!(
            store.get(Path::new("/home/u/workspace/c")).unwrap().view.as_deref(),
            Some("tiles")
        );
    }

    #[test]
    fn serde_defaults_inherit_children_to_false() {
        let json = r#"{"view":"icons","sort_by":"name"}"#;
        let layout: FolderLayout = serde_json::from_str(json).unwrap();
        assert_eq!(layout.view.as_deref(), Some("icons"));
        assert!(!layout.inherit_children);
    }

    #[test]
    fn descendant_key_handles_empty_and_unix_root() {
        assert!(!is_descendant_key("", "/home/u"));
        assert!(!is_descendant_key("", "C:\\Users"));
        assert!(!is_descendant_key("/", "/"));
        assert!(!is_descendant_key("/", ""));
        assert!(!is_descendant_key("/", "C:\\Users"));
        assert!(is_descendant_key("/", "/home/u"));

        let mut store = LayoutStore::default();
        store.set(Path::new("/home/u"), FolderLayout { view: Some("table".into()), ..Default::default() });
        store.folders.insert("".into(), FolderLayout { view: Some("tiles".into()), ..Default::default() });
        store.folders.insert("c:\\users".into(), FolderLayout { view: Some("compact".into()), ..Default::default() });
        store.apply_to_existing_subfolders(
            Path::new("/"),
            FolderLayout { view: Some("icons".into()), ..Default::default() },
        );
        assert!(store.folders.get("/").unwrap().inherit_children);
        assert!(!store.folders.contains_key("/home/u"));
        assert!(store.folders.contains_key(""));
        assert!(store.folders.contains_key("c:\\users"));
    }
}
