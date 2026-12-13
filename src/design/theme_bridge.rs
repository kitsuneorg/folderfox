//! Bridge between FolderFox's semantic [`DesignTokens`] and `gpui_kit::component::Theme`.

use gpui_kit::component::Theme;

use super::tokens::DesignTokens;
use crate::themes;

/// Applies a full [`DesignTokens`] palette onto a `gpui_kit` [`Theme`].
#[allow(dead_code)]
pub fn apply_tokens(t: &mut Theme, tokens: &DesignTokens) {
    let base = tokens.legacy_six().map(themes::color);
    themes::apply(t, base);
    let accent = themes::color(tokens.accent);
    t.colors.popover = themes::color(tokens.raised);
    t.colors.primary = accent;
    t.colors.primary_hover = accent.opacity(0.9);
    t.colors.primary_active = accent.opacity(0.8);
    t.colors.primary_foreground = themes::color(tokens.on_accent);
    t.colors.danger = themes::color(tokens.danger);
    t.colors.success = themes::color(tokens.success);
    t.colors.warning = themes::color(tokens.warning);
    t.colors.info = themes::color(tokens.info);
    t.colors.ring = themes::color(tokens.focus_ring);
    t.colors.list_active = themes::color(tokens.selection);
    t.colors.list_active_border = themes::color(tokens.active_pane);
    t.colors.list_hover = themes::color(tokens.hover);
}
