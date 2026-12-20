//! Customizable toolbar layout (item order, separators, visibility).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// A user-defined command button shown on the toolbar.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomButton {
    pub id: String,
    pub label: String,
    pub icon: String,
    pub command: String,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolbarItem {
    NavButtons,
    AddressBar,
    SearchBox,
    NewFolder,
    DualPane,
    Preview,
    DiskUsage,
    Shelf,
    Duplicates,
    Terminal,
    OpenEditor,
    LocalSend,
    Settings,
    Separator,
    Custom(CustomButton),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolbarLayout {
    pub items: Vec<ToolbarItem>,
    pub compact: bool,
}

impl Default for ToolbarLayout {
    fn default() -> Self {
        Self {
            items: vec![
                ToolbarItem::NavButtons,
                ToolbarItem::AddressBar,
                ToolbarItem::SearchBox,
                ToolbarItem::Separator,
                ToolbarItem::NewFolder,
                ToolbarItem::DualPane,
                ToolbarItem::Preview,
                ToolbarItem::DiskUsage,
                ToolbarItem::Shelf,
                ToolbarItem::Terminal,
                ToolbarItem::Settings,
            ],
            compact: false,
        }
    }
}

impl ToolbarLayout {
    /// Moves the item at `from` to `to` (drag-reorder). False when out of range or unchanged.
    pub fn move_item(&mut self, from: usize, to: usize) -> bool {
        let len = self.items.len();
        if from >= len || to >= len || from == to {
            return false;
        }
        let item = self.items.remove(from);
        self.items.insert(to, item);
        true
    }

    /// Adds the item at the end when missing, removes it when present.
    pub fn toggle_item(&mut self, item: ToolbarItem) {
        if let Some(pos) = self.items.iter().position(|i| *i == item) {
            self.items.remove(pos);
        } else {
            self.items.push(item);
        }
    }

    /// Removes the item at `index`, if any.
    pub fn remove_at(&mut self, index: usize) {
        if index < self.items.len() {
            self.items.remove(index);
        }
    }

    /// Restores the default layout.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Expands placeholder arguments for a custom command button:
    /// `{folder}` = current folder, `{file}` = first selected path, `{files}` = one argument per
    /// selected path, `{name}` = file name of the first selected item.
    pub fn expand_button_args(args: &[String], folder: &Path, selected: &[PathBuf]) -> Vec<String> {
        let folder_s = folder.to_string_lossy().into_owned();
        let first = selected.first();
        let first_s = first.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let name_s = first
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let all_s: Vec<String> = selected.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            if arg == "{files}" {
                out.extend(all_s.iter().cloned());
                continue;
            }
            let mut s = arg.clone();
            if s.contains("{folder}") {
                s = s.replace("{folder}", &folder_s);
            }
            if s.contains("{file}") {
                s = s.replace("{file}", &first_s);
            }
            if s.contains("{name}") {
                s = s.replace("{name}", &name_s);
            }
            if s.contains("{files}") {
                s = s.replace("{files}", &all_s.join(" "));
            }
            out.push(s);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serde_roundtrip_and_defaults() {
        let layout = ToolbarLayout::default();
        let json = serde_json::to_string(&layout).unwrap();
        assert_eq!(serde_json::from_str::<ToolbarLayout>(&json).unwrap(), layout);

        // Old files: enum variants as plain strings, no `compact` field.
        let old = r#"{"items":["NavButtons","AddressBar","Separator","Preview"]}"#;
        let parsed: ToolbarLayout = serde_json::from_str(old).unwrap();
        assert_eq!(
            parsed.items,
            vec![
                ToolbarItem::NavButtons,
                ToolbarItem::AddressBar,
                ToolbarItem::Separator,
                ToolbarItem::Preview,
            ]
        );
        assert!(!parsed.compact);

        // Old enum-only values still decode after adding the Custom variant.
        let one: ToolbarItem = serde_json::from_str("\"Settings\"").unwrap();
        assert_eq!(one, ToolbarItem::Settings);
        let sep: ToolbarItem = serde_json::from_str("\"Separator\"").unwrap();
        assert_eq!(sep, ToolbarItem::Separator);

        // Custom buttons roundtrip; missing fields fall back to defaults.
        let custom = CustomButton {
            id: "run-ff".into(),
            label: "FFmpeg".into(),
            icon: "play".into(),
            command: "ffmpeg".into(),
            args: vec!["-i".into(), "{file}".into()],
        };
        let with_custom = ToolbarLayout {
            items: vec![ToolbarItem::Custom(custom.clone()), ToolbarItem::NavButtons],
            compact: true,
        };
        let json = serde_json::to_string(&with_custom).unwrap();
        let back: ToolbarLayout = serde_json::from_str(&json).unwrap();
        assert_eq!(back, with_custom);
        let bare: ToolbarItem = serde_json::from_str(r#"{"Custom":{"id":"x"}}"#).unwrap();
        assert_eq!(
            bare,
            ToolbarItem::Custom(CustomButton { id: "x".into(), ..Default::default() })
        );
    }

    #[test]
    fn move_toggle_remove_reset() {
        let mut layout = ToolbarLayout::default();
        let first = layout.items[0].clone();
        let second = layout.items[1].clone();
        assert!(layout.move_item(0, 1));
        assert_eq!(layout.items[0], second);
        assert_eq!(layout.items[1], first);
        assert!(!layout.move_item(0, 0));
        assert!(!layout.move_item(0, 999));
        assert!(!layout.move_item(999, 0));
        let len = layout.items.len();
        assert_eq!(layout.items.len(), len);

        // Toggle: remove present, append missing.
        let before = layout.items.len();
        layout.toggle_item(ToolbarItem::Preview);
        assert!(layout.items.len() < before);
        assert!(!layout.items.contains(&ToolbarItem::Preview));
        layout.toggle_item(ToolbarItem::Preview);
        assert_eq!(layout.items.last(), Some(&ToolbarItem::Preview));

        let custom = ToolbarItem::Custom(CustomButton { id: "c1".into(), ..Default::default() });
        layout.toggle_item(custom.clone());
        assert_eq!(layout.items.last(), Some(&custom));
        layout.toggle_item(custom.clone());
        assert!(!layout.items.contains(&custom));

        // Out-of-range removal is a no-op.
        let before = layout.items.clone();
        layout.remove_at(999);
        assert_eq!(layout.items, before);
        layout.remove_at(0);
        assert_eq!(layout.items.len(), before.len() - 1);

        // Reset restores the defaults.
        layout.compact = true;
        layout.reset();
        assert_eq!(layout, ToolbarLayout::default());
    }

    #[test]
    fn expand_button_args_placeholders() {
        let folder = Path::new("/tmp/work");
        let selected = vec![PathBuf::from("/tmp/work/a.txt"), PathBuf::from("/tmp/work/b.txt")];
        let args = vec![
            "--dir".to_string(),
            "{folder}".to_string(),
            "{file}".to_string(),
            "{name}".to_string(),
            "--out={folder}/{name}".to_string(),
            "{files}".to_string(),
            "fixed".to_string(),
        ];
        assert_eq!(
            ToolbarLayout::expand_button_args(&args, folder, &selected),
            vec![
                "--dir",
                "/tmp/work",
                "/tmp/work/a.txt",
                "a.txt",
                "--out=/tmp/work/a.txt",
                "/tmp/work/a.txt",
                "/tmp/work/b.txt",
                "fixed",
            ]
        );

        // No selection: `{files}` adds nothing, `{file}`/`{name}` become empty.
        let args = vec!["{file}".to_string(), "{name}".to_string(), "{files}".to_string(), "{folder}".to_string()];
        assert_eq!(
            ToolbarLayout::expand_button_args(&args, folder, &[]),
            vec!["", "", "/tmp/work"]
        );
    }
}
