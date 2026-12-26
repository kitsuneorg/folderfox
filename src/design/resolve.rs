//! Resolved, immutable design values shared through a GPUI global.
//!
//! [`ResolvedDesign`] folds the active [`Appearance`](crate::settings::Appearance)
//! design spec, legacy radius and per-style scale factors into one copyable
//! value that rendering and hit-testing can read cheaply.

use gpui_kit::component::Theme;
use gpui_kit::{App, Hsla, px, transparent_black};

use super::style::{
    BorderStyle, Density, DesignSpec, DesignTabStyle, MAX_ISLANDS_GAP, MAX_RADIUS, SelectionStyle,
};
use crate::settings::Appearance;

/// Default radius in logical pixels when no design layout is configured.
const DEFAULT_RADIUS: f32 = 6.0;

/// Fully resolved design values for the current frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedDesign {
    /// Panel and control corner radius (0.0..=14.0).
    pub radius: f32,
    /// Larger surface radius derived from `radius` (0.0..=20.0).
    pub radius_lg: f32,
    /// Outer padding and gap between floating workspace islands (0.0..=12.0).
    pub islands_gap: f32,
    /// Row density.
    pub density: Density,
    /// Multiplier applied to Details and compact List row heights.
    pub row_height_scale: f32,
    /// Internal border style.
    pub border_style: BorderStyle,
    /// Multiplier applied to hairline border opacity.
    pub border_alpha: f32,
    /// Row and item selection style.
    pub selection_style: SelectionStyle,
    /// Top-tab visual style.
    pub tab_style: DesignTabStyle,
}

impl Default for ResolvedDesign {
    fn default() -> Self {
        Self {
            radius: DEFAULT_RADIUS,
            radius_lg: (DEFAULT_RADIUS * 1.5).clamp(0.0, 20.0),
            islands_gap: 0.0,
            density: Density::Normal,
            row_height_scale: 1.0,
            border_style: BorderStyle::Hairline,
            border_alpha: 0.72,
            selection_style: SelectionStyle::Fill,
            tab_style: DesignTabStyle::Attached,
        }
    }
}

impl gpui_kit::Global for ResolvedDesign {}

impl ResolvedDesign {
    /// Reads the active resolved design, falling back to defaults before the
    /// first appearance has been applied.
    pub fn get(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    /// Resolves an [`Appearance`] for the given light/dark mode without
    /// mutating any GPUI state.
    pub fn from_appearance(a: &Appearance, dark: bool) -> Self {
        let spec: DesignSpec = a.effective_design(dark);
        let mut layout = spec.layout.unwrap_or_default();
        // Legacy `appearance.json` files only stored `radius`; keep honoring it
        // whenever the new design layout has not supplied its own radius.
        if let Some(radius) = a.radius
            && a.design.as_ref().and_then(|d| d.layout.as_ref()).is_none()
        {
            layout.radius = radius;
        }
        let radius = layout.radius.clamp(0.0, MAX_RADIUS);
        let islands_gap = layout.islands_gap.clamp(0.0, MAX_ISLANDS_GAP);
        let radius_lg = (radius * 1.5).clamp(0.0, 20.0);
        let row_height_scale = match layout.density {
            Density::Compact => 0.86,
            Density::Normal => 1.0,
            Density::Cozy => 1.16,
        };
        let border_alpha = match layout.border_style {
            BorderStyle::None => 0.0,
            BorderStyle::Hairline => 0.72,
            BorderStyle::Crisp => 1.0,
        };
        Self {
            radius,
            radius_lg,
            islands_gap,
            density: layout.density,
            row_height_scale,
            border_style: layout.border_style,
            border_alpha,
            selection_style: layout.selection_style,
            tab_style: layout.tab_style,
        }
    }

    /// Resolves the appearance, updates the theme's shared radii and stores
    /// the result as a GPUI global.
    pub fn apply(a: &Appearance, dark: bool, cx: &mut App) -> Self {
        let resolved = Self::from_appearance(a, dark);
        {
            let theme = Theme::global_mut(cx);
            theme.radius = px(resolved.radius);
            theme.radius_lg = px(resolved.radius_lg);
        }
        cx.set_global(resolved);
        resolved
    }

    /// Applies the resolved border style to a base border color.
    pub fn border_color(&self, base_border: Hsla) -> Hsla {
        match self.border_style {
            BorderStyle::None => transparent_black(),
            BorderStyle::Hairline => base_border.opacity(self.border_alpha),
            BorderStyle::Crisp => base_border,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::design::style::DesignLayout;

    fn with_layout(layout: DesignLayout) -> Appearance {
        Appearance {
            design: Some(DesignSpec { surface: None, layout: Some(layout) }),
            ..Default::default()
        }
    }

    #[test]
    fn defaults_are_stable() {
        let d = ResolvedDesign::default();
        assert_eq!(d.radius, 6.0);
        assert_eq!(d.radius_lg, 9.0);
        assert_eq!(d.islands_gap, 0.0);
        assert_eq!(d.density, Density::Normal);
        assert_eq!(d.row_height_scale, 1.0);
        assert_eq!(d.border_style, BorderStyle::Hairline);
        assert_eq!(d.border_alpha, 0.72);
        assert_eq!(d.selection_style, SelectionStyle::Fill);
        assert_eq!(d.tab_style, DesignTabStyle::Attached);
    }

    #[test]
    fn radius_and_islands_gap_clamp() {
        let high = ResolvedDesign::from_appearance(
            &with_layout(DesignLayout { radius: 40.0, islands_gap: 90.0, ..Default::default() }),
            true,
        );
        assert_eq!(high.radius, MAX_RADIUS);
        assert_eq!(high.radius_lg, 20.0);
        assert_eq!(high.islands_gap, MAX_ISLANDS_GAP);

        let low = ResolvedDesign::from_appearance(
            &with_layout(DesignLayout { radius: -5.0, islands_gap: -3.0, ..Default::default() }),
            false,
        );
        assert_eq!(low.radius, 0.0);
        assert_eq!(low.radius_lg, 0.0);
        assert_eq!(low.islands_gap, 0.0);
    }

    #[test]
    fn density_scales_row_height() {
        for (density, expected) in [(Density::Compact, 0.86), (Density::Normal, 1.0), (Density::Cozy, 1.16)] {
            let d = ResolvedDesign::from_appearance(
                &with_layout(DesignLayout { density, ..Default::default() }),
                true,
            );
            assert_eq!(d.density, density);
            assert!((d.row_height_scale - expected).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn border_style_maps_to_alpha() {
        for (style, expected) in [
            (BorderStyle::None, 0.0),
            (BorderStyle::Hairline, 0.72),
            (BorderStyle::Crisp, 1.0),
        ] {
            let d = ResolvedDesign::from_appearance(
                &with_layout(DesignLayout { border_style: style, ..Default::default() }),
                false,
            );
            assert_eq!(d.border_style, style);
            assert!((d.border_alpha - expected).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn legacy_appearance_radius_is_honored_without_design_layout() {
        let legacy = Appearance { radius: Some(10.0), ..Default::default() };
        let d = ResolvedDesign::from_appearance(&legacy, true);
        assert_eq!(d.radius, 10.0);
        assert_eq!(d.radius_lg, 15.0);

        let clamped = ResolvedDesign::from_appearance(&Appearance { radius: Some(99.0), ..Default::default() }, false);
        assert_eq!(clamped.radius, MAX_RADIUS);

        // A layout in the new design spec takes precedence over legacy radius.
        let both = Appearance {
            radius: Some(10.0),
            design: Some(DesignSpec {
                surface: None,
                layout: Some(DesignLayout { radius: 4.0, ..Default::default() }),
            }),
            ..Default::default()
        };
        assert_eq!(ResolvedDesign::from_appearance(&both, true).radius, 4.0);
    }

    #[test]
    fn border_color_respects_border_style() {
        let base = gpui_kit::hsla(0.0, 1.0, 0.5, 1.0);
        let none = ResolvedDesign::from_appearance(
            &with_layout(DesignLayout { border_style: BorderStyle::None, ..Default::default() }),
            true,
        );
        assert_eq!(none.border_color(base), transparent_black());

        let hairline = ResolvedDesign::default();
        assert!((hairline.border_color(base).a - 0.72).abs() < f32::EPSILON);

        let crisp = ResolvedDesign::from_appearance(
            &with_layout(DesignLayout { border_style: BorderStyle::Crisp, ..Default::default() }),
            true,
        );
        assert_eq!(crisp.border_color(base), base);
    }
}
