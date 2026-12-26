//! Semantic color tokens for FolderFox Carbon and theme presets.

/// Complete semantic color palette (RGB hex values `0xRRGGBB`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct DesignTokens {
    pub dark: bool,
    // Core surfaces & text
    pub canvas: u32,
    pub surface: u32,
    pub raised: u32,
    pub border: u32,
    pub text: u32,
    pub muted: u32,
    // Accent & selection
    pub accent: u32,
    pub on_accent: u32,
    pub selection: u32,
    pub inactive_selection: u32,
    pub hover: u32,
    pub pressed: u32,
    pub focus_ring: u32,
    pub active_pane: u32,
    pub drop_target: u32,
    // Status & states
    pub danger: u32,
    pub success: u32,
    pub warning: u32,
    pub info: u32,
    pub cut_text: u32,
    pub disabled_text: u32,
    pub scrollbar_thumb: u32,
}

impl DesignTokens {
    /// FolderFox Carbon — warm graphite dark default with terracotta fox accent.
    pub const CARBON: Self = Self {
        dark: true,
        canvas: 0x121110,
        surface: 0x1C1A18,
        raised: 0x252220,
        border: 0x322E2B,
        text: 0xECEAE6,
        muted: 0xA39E99,
        accent: 0xE5714A,
        on_accent: 0x121110,
        selection: 0x38251E,
        inactive_selection: 0x2A2725,
        hover: 0x23201E,
        pressed: 0x322E2B,
        focus_ring: 0xF08C69,
        active_pane: 0xE5714A,
        drop_target: 0x7BAEE8,
        danger: 0xF08B8B,
        success: 0x86B89B,
        warning: 0xDDB77C,
        info: 0x95B9E8,
        cut_text: 0xA39E99,
        disabled_text: 0x87827D,
        scrollbar_thumb: 0x5A5550,
    };

    /// FolderFox Carbon Light — warm alabaster light counterpart with WCAG AA contrast
    /// and distinct visual roles for active pane, keyboard focus, and drop targets.
    pub const CARBON_LIGHT: Self = Self {
        dark: false,
        canvas: 0xF7F5F2,
        surface: 0xEFECE7,
        raised: 0xFFFFFF,
        border: 0xD8D2C9,
        text: 0x1D1A17,
        muted: 0x5E5852,
        accent: 0xAD401B,
        on_accent: 0xFFFFFF,
        selection: 0xF4DDD3,
        inactive_selection: 0xE6E1DA,
        hover: 0xEAE5DE,
        pressed: 0xDDD6CC,
        focus_ring: 0x943514,
        active_pane: 0xAD401B,
        drop_target: 0x1F65B7,
        danger: 0xB82E2E,
        success: 0x216E43,
        warning: 0x8A5A10,
        info: 0x1F65B7,
        cut_text: 0x6E6760,
        disabled_text: 0x76706A,
        scrollbar_thumb: 0xB8B1A8,
    };

    /// Six legacy base colors `[bg, panel, fg, muted, border, hover]` compatible with `src/themes.rs`.
    pub const fn legacy_six(&self) -> [u32; 6] {
        [self.canvas, self.surface, self.text, self.muted, self.border, self.hover]
    }
}

/// Computes WCAG 2.1 relative luminance for a `0xRRGGBB` sRGB color.
pub fn relative_luminance(rgb: u32) -> f32 {
    fn channel(v: u8) -> f32 {
        let s = f32::from(v) / 255.0;
        if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    }
    let r = channel(((rgb >> 16) & 0xFF) as u8);
    let g = channel(((rgb >> 8) & 0xFF) as u8);
    let b = channel((rgb & 0xFF) as u8);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Computes WCAG 2.1 contrast ratio (`1.0..=21.0`) between two `0xRRGGBB` colors.
pub fn contrast_ratio(fg: u32, bg: u32) -> f32 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Maximum allowed JSON theme file size on import (64 KiB).
#[allow(dead_code)]
pub const MAX_THEME_FILE_BYTES: usize = 64 * 1024;
#[allow(dead_code)]
pub const THEME_SCHEMA_VERSION: u32 = 1;

/// Versioned JSON theme import/export schema (`FEN-031.5`).
/// Purely declarative hex tokens — never contains executable code or URLs.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
pub struct ThemeFileV1 {
    pub schema_version: u32,
    pub name: String,
    pub dark: bool,
    pub canvas: String,
    pub surface: String,
    pub raised: String,
    pub border: String,
    pub text: String,
    pub muted: String,
    pub accent: String,
    pub selection: String,
    pub danger: String,
    /// Optional for older v1 files. Export preserves a hand-picked hover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover: Option<String>,
}

fn parse_hex_rgb(s: &str) -> Result<u32, String> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid hex color '{s}'"));
    }
    u32::from_str_radix(h, 16).map_err(|e| e.to_string())
}

#[allow(dead_code)]
impl ThemeFileV1 {
    /// Parses and validates a versioned JSON theme file without touching active state.
    pub fn parse_json(raw: &str) -> Result<(String, DesignTokens), String> {
        if raw.len() > MAX_THEME_FILE_BYTES {
            return Err(format!("theme file exceeds {MAX_THEME_FILE_BYTES} bytes"));
        }
        let file: Self = serde_json::from_str(raw).map_err(|e| format!("invalid theme json: {e}"))?;
        if file.schema_version != THEME_SCHEMA_VERSION {
            return Err(format!(
                "unsupported theme schema_version {} (expected {THEME_SCHEMA_VERSION})",
                file.schema_version
            ));
        }
        let name = file.name.trim().to_string();
        let name_chars = name.chars().count();
        if name_chars == 0 || name_chars > 40 || name.chars().any(|c| c.is_control()) {
            return Err("theme name must be 1..=40 characters without control characters".into());
        }
        let mut tokens = DesignTokens::CARBON;
        tokens.dark = file.dark;
        tokens.canvas = parse_hex_rgb(&file.canvas)?;
        tokens.surface = parse_hex_rgb(&file.surface)?;
        tokens.raised = parse_hex_rgb(&file.raised)?;
        tokens.border = parse_hex_rgb(&file.border)?;
        tokens.text = parse_hex_rgb(&file.text)?;
        tokens.muted = parse_hex_rgb(&file.muted)?;
        tokens.hover = match &file.hover {
            Some(hex) => parse_hex_rgb(hex)?,
            None => {
                // Derive the lift from this theme, including for light imports.
                let bg = crate::themes::color(tokens.canvas);
                let fg = crate::themes::color(tokens.text);
                let hover = crate::themes::mix(bg, fg, 0.065);
                crate::themes::rgb_u32(hover)
            }
        };
        tokens.accent = parse_hex_rgb(&file.accent)?;
        tokens.focus_ring = tokens.accent;
        tokens.active_pane = tokens.accent;
        tokens.drop_target = tokens.accent;
        tokens.selection = parse_hex_rgb(&file.selection)?;
        tokens.danger = parse_hex_rgb(&file.danger)?;
        Ok((name, tokens))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carbon_meets_wcag_aa_for_primary_pairs() {
        let c = DesignTokens::CARBON;
        assert!(contrast_ratio(c.text, c.canvas) >= 4.5, "text on canvas");
        assert!(contrast_ratio(c.text, c.surface) >= 4.5, "text on surface");
        assert!(contrast_ratio(c.text, c.raised) >= 4.5, "text on raised");
        assert!(contrast_ratio(c.text, c.selection) >= 4.5, "text on selection");
        assert!(contrast_ratio(c.muted, c.canvas) >= 4.5, "muted on canvas");
        assert!(contrast_ratio(c.on_accent, c.accent) >= 4.5, "on_accent on accent");
        assert!(contrast_ratio(c.danger, c.canvas) >= 4.5, "danger on canvas");
        assert_ne!(c.active_pane, c.drop_target, "active pane and drop target should be distinct");
    }

    #[test]
    fn carbon_light_meets_wcag_aa_for_primary_pairs() {
        let c = DesignTokens::CARBON_LIGHT;
        assert!(!c.dark);
        assert!(contrast_ratio(c.text, c.canvas) >= 4.5, "light text on canvas");
        assert!(contrast_ratio(c.text, c.surface) >= 4.5, "light text on surface");
        assert!(contrast_ratio(c.text, c.raised) >= 4.5, "light text on raised");
        assert!(contrast_ratio(c.text, c.selection) >= 4.5, "light text on selection");
        assert!(contrast_ratio(c.muted, c.canvas) >= 4.5, "light muted on canvas");
        assert!(contrast_ratio(c.on_accent, c.accent) >= 4.5, "light on_accent on accent");
        assert!(contrast_ratio(c.danger, c.canvas) >= 4.5, "light danger on canvas");
        assert!(contrast_ratio(c.success, c.canvas) >= 4.5, "light success on canvas");
        assert!(contrast_ratio(c.info, c.canvas) >= 4.5, "light info on canvas");
        assert_ne!(c.active_pane, c.drop_target, "light active pane and drop target should be distinct");
    }

    #[test]
    fn theme_file_v1_validates_schema_and_hex() {
        let valid = r##"{
            "schema_version": 1,
            "name": "Carbon Custom",
            "dark": true,
            "canvas": "#111111",
            "surface": "#1C1C1C",
            "raised": "#252525",
            "border": "#303030",
            "text": "#E7E7E7",
            "muted": "#A1A1AA",
            "accent": "#829DE0",
            "selection": "#2B3548",
            "danger": "#F08B8B"
        }"##;
        let (name, t) = ThemeFileV1::parse_json(valid).unwrap();
        assert_eq!(name, "Carbon Custom");
        assert_eq!(t.canvas, 0x111111);
        assert_eq!(t.accent, 0x829DE0);

        assert!(ThemeFileV1::parse_json(&valid.replace("\"schema_version\": 1", "\"schema_version\": 9")).is_err());
        assert!(ThemeFileV1::parse_json(&valid.replace("#829DE0", "not-a-color")).is_err());
        assert!(
            ThemeFileV1::parse_json(&valid.replace(
                "\"Carbon Custom\"",
                &format!("\"{}\"", "x".repeat(41))
            ))
            .is_err()
        );
        assert!(
            ThemeFileV1::parse_json(&valid.replace("\"Carbon Custom\"", "\"Bad\\u0007Name\"")).is_err()
        );
        let forty = format!("\"{}\"", "я".repeat(40));
        assert!(ThemeFileV1::parse_json(&valid.replace("\"Carbon Custom\"", &forty)).is_ok());
    }
}
