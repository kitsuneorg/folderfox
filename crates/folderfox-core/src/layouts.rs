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
        if cfg!(windows) {
            trimmed.to_lowercase()
        } else {
            trimmed.to_string()
        }
    }

    pub fn get(&self, dir: &Path) -> Option<FolderLayout> {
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
        None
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
}
