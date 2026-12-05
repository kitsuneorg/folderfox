//! Customizable toolbar layout (item order, separators, visibility).

use serde::{Deserialize, Serialize};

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
