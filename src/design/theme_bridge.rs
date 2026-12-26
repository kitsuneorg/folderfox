//! Resolve palette defaults, manual overrides and interaction colours once.

use gpui_kit::component::Theme;

use super::tokens::DesignTokens;
use crate::{glass, settings::Appearance, themes};

pub fn apply_palette(t: &mut Theme, a: &Appearance, accent: Option<u32>) {
    let dark = t.mode.is_dark();
    let mode = if dark { "dark" } else { "light" };
    let key = a.preset_of(dark);
    let user = a.user_theme(dark);
    let builtin = key.and_then(themes::preset).filter(|p| p.dark == dark);
    let palette = user.as_ref().map(|u| u.colors).or_else(|| builtin.map(|p| p.colors));
    let mut base = palette.map(|colors| colors.map(themes::color)).unwrap_or_else(|| themes::base_of(t));
    let mut changed = palette.is_some();
    let mut own_panel = false;
    for (i, (role, _)) in themes::ROLES.iter().enumerate() {
        if let Some(c) = a.colors.get(&format!("{mode}.{role}")).and_then(|h| themes::parse(h)) {
            base[i] = c;
            changed = true;
            own_panel |= *role == "panel";
        }
    }
    if changed {
        themes::apply(t, base);
    }

    let mut theme_accent = user
        .as_ref()
        .and_then(|u| u.accent)
        .or_else(|| builtin.and_then(|p| p.accent));
    if dark && key == Some("carbon") {
        let c = DesignTokens::CARBON;
        theme_accent = Some(c.accent);
        if !own_panel {
            t.popover = themes::color(c.raised);
        }
        t.danger = themes::color(c.danger);
        t.success = themes::color(c.success);
        t.warning = themes::color(c.warning);
        t.info = themes::color(c.info);
    }
    if dark && key == Some("contrast-dark") {
        // Keep high-contrast semantics: the preset supplies the near-black
        // surfaces and bright accent; give status colors bright ink that stays
        // legible on those surfaces instead of falling back to dim defaults.
        if !own_panel {
            t.popover = t.sidebar;
        }
        t.danger = themes::color(0xFF7B7B);
        t.success = themes::color(0x6FE08A);
        t.warning = themes::color(0xFFD166);
        t.info = themes::color(0x7CC8FF);
    }
    if let Some(rgb) = accent.or(theme_accent) {
        let color = themes::color(rgb);
        let ink = glass::text_on(color);
        // Keep the text readable even while hovering a primary action.
        let toward = if ink.l > 0.5 { themes::color(0) } else { themes::color(0xffffff) };
        t.primary = color;
        t.primary_hover = themes::mix(color, toward, 0.08);
        t.primary_active = themes::mix(color, toward, 0.16);
        t.primary_foreground = ink;
        t.button_primary = color;
        t.button_primary_foreground = ink;
        t.button_primary_hover = t.primary_hover;
        t.button_primary_active = t.primary_active;
        t.ring = color;
        t.list_active_border = color;
        t.list_active = if dark && key == Some("carbon") && rgb == DesignTokens::CARBON.accent {
            themes::color(DesignTokens::CARBON.selection)
        } else if (dark && key == Some("contrast-dark")) || (!dark && key == Some("contrast")) {
            // Contrast presets keep a stronger tint so selection stays visible.
            color.opacity(0.32)
        } else {
            color.opacity(0.18)
        };
    }
    if let Some(states) = user.and_then(|u| u.states) {
        if !own_panel {
            t.popover = themes::color(states.raised);
        }
        t.list_active = themes::color(states.selection);
        t.danger = themes::color(states.danger);
    }
    themes::mark_chosen(t);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{design::tokens::contrast_ratio, settings::ACCENTS, themes::rgb_u32};
    use gpui_kit::component::ThemeMode;

    fn carbon(a: &Appearance, accent: Option<u32>) -> Theme {
        let mut t = Theme::default();
        t.mode = ThemeMode::Dark;
        apply_palette(&mut t, a, accent);
        t
    }

    #[test]
    fn carbon_keeps_manual_overrides_and_status_colours() {
        let mut a = Appearance { dark_preset: Some("carbon".into()), ..Default::default() };
        let overrides = [0x183344, 0x124527, 0xfef3d7, 0xc3b4aa, 0x859091, 0x314251];
        for ((key, _), value) in themes::ROLES.iter().zip(overrides) {
            a.colors.insert(format!("dark.{key}"), format!("{value:06x}"));
        }
        a.colors.insert("light.bg".into(), "ffffff".into());
        let t = carbon(&a, None);
        assert_eq!(themes::base_of(&t).map(rgb_u32), overrides);
        assert_eq!(t.popover, t.sidebar);
        assert_eq!(t.list_hover, t.accent);
        assert_eq!(rgb_u32(t.danger), DesignTokens::CARBON.danger);
    }

    #[test]
    fn all_primary_button_states_have_legible_text() {
        let a = Appearance { dark_preset: Some("carbon".into()), ..Default::default() };
        let default = carbon(&a, None);
        for (_, hex) in ACCENTS {
            let rgb = u32::from_str_radix(hex, 16).unwrap();
            let t = carbon(&a, Some(rgb));
            if rgb == DesignTokens::CARBON.accent {
                assert_eq!(t.primary_foreground, default.primary_foreground);
                assert_eq!(t.list_active, default.list_active);
            }
            assert_eq!(t.button_primary_foreground, t.primary_foreground);
            assert_eq!(t.button_primary, t.primary);
            assert_eq!(t.button_primary_hover, t.primary_hover);
            assert_eq!(t.button_primary_active, t.primary_active);
            for bg in [t.primary, t.primary_hover, t.primary_active] {
                assert!(contrast_ratio(rgb_u32(t.primary_foreground), rgb_u32(bg)) >= 4.5, "{hex}");
            }
        }
    }
}
