//! Declarative Design System v2 data model (surface and layout settings).
//!
//! Pure serializable data with validation; no GPUI rendering imports.

/// Current theme design schema version (`"design_version": 2`).
pub const DESIGN_VERSION: u32 = 2;
/// Maximum corner radius in pixels.
pub const MAX_RADIUS: f32 = 14.0;
/// Maximum gap between islands in pixels.
pub const MAX_ISLANDS_GAP: f32 = 12.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    Compact,
    #[default]
    Normal,
    Cozy,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BorderStyle {
    None,
    #[default]
    Hairline,
    Crisp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionStyle {
    #[default]
    Fill,
    Outline,
    LeftBar,
    Pill,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesignTabStyle {
    #[default]
    Attached,
    Underline,
    Pill,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceMode {
    #[default]
    Solid,
    Blur,
    Mica,
    Wallpaper,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContrastPolicy {
    #[default]
    Warn,
    Protect,
    HighContrast,
}

/// Window surface treatment from `"surface"` in a Theme Schema v2 file.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DesignSurface {
    pub mode: SurfaceMode,
    pub opacity: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tint_top: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tint_bottom: Option<String>,
    pub rim: f32,
    pub solid_files: bool,
    pub contrast_policy: ContrastPolicy,
}

impl Default for DesignSurface {
    fn default() -> Self {
        Self {
            mode: SurfaceMode::Solid,
            opacity: 0.78,
            tint_top: None,
            tint_bottom: None,
            rim: 0.0,
            solid_files: false,
            contrast_policy: ContrastPolicy::Warn,
        }
    }
}

/// Layout shape and density from `"layout"` in a Theme Schema v2 file.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DesignLayout {
    pub radius: f32,
    pub islands_gap: f32,
    pub density: Density,
    pub border_style: BorderStyle,
    pub selection_style: SelectionStyle,
    pub tab_style: DesignTabStyle,
}

impl Default for DesignLayout {
    fn default() -> Self {
        Self {
            radius: 6.0,
            islands_gap: 0.0,
            density: Density::Normal,
            border_style: BorderStyle::Hairline,
            selection_style: SelectionStyle::Fill,
            tab_style: DesignTabStyle::Attached,
        }
    }
}

/// Optional design section of a theme or user appearance override.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DesignSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<DesignSurface>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<DesignLayout>,
}

impl DesignSpec {
    pub fn is_empty(&self) -> bool {
        self.surface.is_none() && self.layout.is_none()
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(surface) = &self.surface {
            if !surface.opacity.is_finite() || !(0.0..=1.0).contains(&surface.opacity) {
                return Err(format!("surface.opacity out of range 0..=1: {}", surface.opacity));
            }
            if !surface.rim.is_finite() || !(0.0..=1.0).contains(&surface.rim) {
                return Err(format!("surface.rim out of range 0..=1: {}", surface.rim));
            }
            if let Some(tint) = &surface.tint_top {
                parse_hex_rgb(tint).map_err(|e| format!("surface.tint_top: {e}"))?;
            }
            if let Some(tint) = &surface.tint_bottom {
                parse_hex_rgb(tint).map_err(|e| format!("surface.tint_bottom: {e}"))?;
            }
        }
        if let Some(layout) = &self.layout {
            if !layout.radius.is_finite() || !(0.0..=MAX_RADIUS).contains(&layout.radius) {
                return Err(format!(
                    "layout.radius out of range 0..={MAX_RADIUS}: {}",
                    layout.radius
                ));
            }
            if !layout.islands_gap.is_finite() || !(0.0..=MAX_ISLANDS_GAP).contains(&layout.islands_gap) {
                return Err(format!(
                    "layout.islands_gap out of range 0..={MAX_ISLANDS_GAP}: {}",
                    layout.islands_gap
                ));
            }
        }
        Ok(())
    }
}

/// Parses an RGB hex color (`RRGGBB` or `#RRGGBB`) into `0xRRGGBB`.
pub fn parse_hex_rgb(s: &str) -> Result<u32, String> {
    let trimmed = s.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid hex color '{s}'"));
    }
    u32::from_str_radix(hex, 16).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_validate_and_parse_hex() {
        let spec = DesignSpec::default();
        assert!(spec.is_empty());
        assert!(spec.validate().is_ok());

        let full = DesignSpec {
            surface: Some(DesignSurface {
                mode: SurfaceMode::Blur,
                opacity: 0.6,
                tint_top: Some("#112233".into()),
                tint_bottom: Some("445566".into()),
                rim: 0.25,
                solid_files: true,
                contrast_policy: ContrastPolicy::Protect,
            }),
            layout: Some(DesignLayout {
                radius: 8.0,
                islands_gap: 2.5,
                density: Density::Compact,
                border_style: BorderStyle::Crisp,
                selection_style: SelectionStyle::LeftBar,
                tab_style: DesignTabStyle::Pill,
            }),
        };
        assert!(!full.is_empty());
        assert!(full.validate().is_ok());

        assert_eq!(parse_hex_rgb("#89ABCD").unwrap(), 0x89ABCD);
        assert_eq!(parse_hex_rgb("89abcd").unwrap(), 0x89ABCD);
        assert!(parse_hex_rgb("12345").is_err());
        assert!(parse_hex_rgb("#zzzzzz").is_err());
        assert!(parse_hex_rgb("##123456").is_err());
    }

    #[test]
    fn rejects_out_of_range_values() {
        let mut spec = DesignSpec::default();
        let surface = DesignSurface { opacity: 1.5, ..Default::default() };
        spec.surface = Some(surface);
        assert!(spec.validate().is_err());

        spec.surface = Some(DesignSurface { opacity: -0.1, ..Default::default() });
        assert!(spec.validate().is_err());

        spec.surface = Some(DesignSurface { rim: 2.0, ..Default::default() });
        assert!(spec.validate().is_err());

        spec.surface = Some(DesignSurface { tint_top: Some("not-hex".into()), ..Default::default() });
        assert!(spec.validate().is_err());

        spec.surface = None;
        spec.layout = Some(DesignLayout { radius: MAX_RADIUS + 0.1, ..Default::default() });
        assert!(spec.validate().is_err());

        spec.layout = Some(DesignLayout { islands_gap: MAX_ISLANDS_GAP + 0.1, ..Default::default() });
        assert!(spec.validate().is_err());

        spec.layout = Some(DesignLayout { radius: -1.0, ..Default::default() });
        assert!(spec.validate().is_err());
    }

    #[test]
    fn serde_roundtrip_and_unknown_fields() {
        let spec = DesignSpec {
            surface: Some(DesignSurface {
                mode: SurfaceMode::Wallpaper,
                opacity: 0.5,
                tint_top: Some("#102030".into()),
                tint_bottom: None,
                rim: 0.0,
                solid_files: false,
                contrast_policy: ContrastPolicy::HighContrast,
            }),
            layout: Some(DesignLayout {
                radius: 4.0,
                islands_gap: 1.0,
                density: Density::Cozy,
                border_style: BorderStyle::None,
                selection_style: SelectionStyle::Outline,
                tab_style: DesignTabStyle::Underline,
            }),
        };
        let json = serde_json::to_string(&spec).unwrap();
        let back: DesignSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(back, spec);
        assert!(!json.contains("tint_bottom"), "None optional fields are skipped");

        assert!(
            serde_json::from_str::<DesignSurface>(r#"{"mode":"blur","unknown":1}"#).is_err(),
            "unknown surface field must be rejected"
        );
        assert!(
            serde_json::from_str::<DesignLayout>(r#"{"radius":4,"bogus":true}"#).is_err(),
            "unknown layout field must be rejected"
        );
        assert!(
            serde_json::from_str::<DesignSpec>(r#"{"other":null}"#).is_err(),
            "unknown design field must be rejected"
        );
        assert!(
            serde_json::from_str::<DesignSurface>(r#"{"mode":"laser"}"#).is_err(),
            "unknown enum variant must be rejected"
        );
    }
}
