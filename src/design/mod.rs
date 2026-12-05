//! FolderFox Design System foundation (`FEN-020.2`).
//!
//! Single source of truth for semantic design tokens (Carbon default + presets)
//! and the bridge into `gpui_kit::component::Theme`.

#[cfg(feature = "dev")]
pub mod gallery;
pub mod theme_bridge;
pub mod tokens;
