//! Colour palettes on top of gpui-kit's light and dark themes: a few ready
//! ones per mode and the user's own colours, each set as six base colours
//! the rest of the theme is derived from.

use gpui_kit::component::Theme;
use gpui_kit::{Hsla, Rgba};

/// The base colours, in this order: background, panels (sidebar, title and
/// status bars, menus), text, dimmed text, borders, hover.
pub const ROLES: [(&str, &str); 6] = [
    ("bg", "Фон"),
    ("panel", "Панели и меню"),
    ("fg", "Текст"),
    ("muted", "Приглушённый текст"),
    ("border", "Рамки"),
    ("hover", "Наведение"),
];

pub struct Preset {
    pub key: &'static str,
    pub name: &'static str,
    pub dark: bool,
    /// RGB in the order of `ROLES`.
    pub colors: [u32; 6],
    /// Community presets are listed apart from the original ones.
    pub community: bool,
    /// Accent chosen for legible (WCAG AA/AAA) contrast on the theme's surfaces.
    pub accent: Option<u32>,
}

const fn community(key: &'static str, name: &'static str, dark: bool, colors: [u32; 6], accent: u32) -> Preset {
    Preset { key, name, dark, colors, community: true, accent: Some(accent) }
}

pub const PRESETS: &[Preset] = &[
    Preset { key: "carbon", name: "Карбон", dark: true, colors: crate::design::tokens::DesignTokens::CARBON.legacy_six(), community: false, accent: Some(0xe5714a) },
    Preset { key: "contrast-dark", name: "Контрастная тёмная", dark: true, colors: [0x000000, 0x101010, 0xffffff, 0xc8c8c8, 0x767676, 0x222222], community: false, accent: Some(0xff9e7d) },
    Preset { key: "carbon-light", name: "Карбон светлая", dark: false, colors: crate::design::tokens::DesignTokens::CARBON_LIGHT.legacy_six(), community: false, accent: Some(crate::design::tokens::DesignTokens::CARBON_LIGHT.accent) },
    Preset { key: "contrast", name: "Контрастная", dark: false, colors: [0xffffff, 0xf0f0f0, 0x000000, 0x3a3a3a, 0x8a8a8a, 0xdcdcdc], community: false, accent: Some(0x782b11) },
];

/// Previously built-in palettes kept for one-time migration into user themes
/// (`migrated-<key>.json`) so saved `appearance.json` presets keep working.
const LEGACY_PRESETS: &[Preset] = &[
    Preset { key: "slate", name: "Сланцевая", dark: true, colors: [0x16181d, 0x1e2128, 0xe6e9ef, 0x8e95a5, 0x2c313c, 0x282d37], community: false, accent: Some(0xe6754f) },
    Preset { key: "graphite", name: "Графит", dark: true, colors: [0x1e1f22, 0x2b2d30, 0xdfe1e5, 0x9ea1a6, 0x393b40, 0x35373b], community: false, accent: Some(0xe98766) },
    Preset { key: "midnight", name: "Полночь", dark: true, colors: [0x101622, 0x172030, 0xe4e9f2, 0x93a1b7, 0x263248, 0x1e293d], community: false, accent: Some(0xe5714a) },
    Preset { key: "oled", name: "Чёрная", dark: true, colors: [0x000000, 0x0a0a0a, 0xe5e5e5, 0x8a8a8a, 0x1f1f1f, 0x1a1a1a], community: false, accent: Some(0xe5714a) },
    Preset { key: "forest", name: "Лес", dark: true, colors: [0x15201b, 0x1b2a23, 0xdce8e0, 0x8aa396, 0x2a3d33, 0x24362d], community: false, accent: Some(0xe77f5b) },
    Preset { key: "coffee", name: "Кофе", dark: true, colors: [0x211b17, 0x2b231e, 0xece3da, 0xa3958a, 0x3d322b, 0x372d26], community: false, accent: Some(0xe67954) },
    Preset { key: "plum", name: "Слива", dark: true, colors: [0x1d1724, 0x261e30, 0xe9e1f2, 0x9d90ad, 0x382c46, 0x31263e], community: false, accent: Some(0xe5724b) },
    Preset { key: "paper", name: "Бумага", dark: false, colors: [0xfbf7ef, 0xf2ecdf, 0x2b2620, 0x6d6255, 0xe0d7c5, 0xe9e1d1], community: false, accent: Some(0xae3e19) },
    Preset { key: "frost", name: "Иней", dark: false, colors: [0xf7f9fc, 0xeef2f8, 0x1e2633, 0x5e687d, 0xd9e0ea, 0xe3e9f2], community: false, accent: Some(0xb5411a) },
    Preset { key: "mint", name: "Мята", dark: false, colors: [0xf5fbf8, 0xe9f5ef, 0x1d2a24, 0x546f62, 0xd3e6dc, 0xdeefe6], community: false, accent: Some(0xb7421a) },
    // Community dark themes.
    community("catppuccin-mocha", "Catppuccin Mocha", true, [0x1e1e2e, 0x181825, 0xcdd6f4, 0xa6adc8, 0x45475a, 0x313244], 0x89b4fa),
    community("catppuccin-macchiato", "Catppuccin Macchiato", true, [0x24273a, 0x1e2030, 0xcad3f5, 0xa5adcb, 0x494d64, 0x363a4f], 0x8aadf4),
    community("catppuccin-frappe", "Catppuccin Frappé", true, [0x303446, 0x292c3c, 0xc6d0f5, 0xb5bfe2, 0x51576d, 0x414559], 0xa2b5e7),
    community("tokyo-night", "Tokyo Night", true, [0x1a1b26, 0x16161e, 0xc0caf5, 0xa9b1d6, 0x3b4261, 0x292e42], 0x7aa2f7),
    community("tokyo-night-storm", "Tokyo Night Storm", true, [0x24283b, 0x1f2335, 0xc0caf5, 0xa9b1d6, 0x3b4261, 0x292e42], 0x7aa2f7),
    community("dracula", "Dracula", true, [0x282a36, 0x21222c, 0xf8f8f2, 0xbdc1d8, 0x44475a, 0x343746], 0xbd93f9),
    community("nord", "Nord", true, [0x2e3440, 0x292e39, 0xeceff4, 0xb8c0cc, 0x434c5e, 0x3b4252], 0x88c0d0),
    community("gruvbox-dark", "Gruvbox Dark", true, [0x282828, 0x1d2021, 0xebdbb2, 0xbdae93, 0x504945, 0x3c3836], 0xfabd2f),
    community("one-dark", "One Dark", true, [0x282c34, 0x21252b, 0xabb2bf, 0x9da5b4, 0x3e4451, 0x2c313a], 0x61afef),
    community("rose-pine", "Rosé Pine", true, [0x191724, 0x1f1d2e, 0xe0def4, 0x908caa, 0x403d52, 0x26233a], 0xc4a7e7),
    community("rose-pine-moon", "Rosé Pine Moon", true, [0x232136, 0x2a273f, 0xe0def4, 0xa5a1bd, 0x44415a, 0x393552], 0xc4a7e7),
    community("kanagawa", "Kanagawa", true, [0x1f1f28, 0x16161d, 0xdcd7ba, 0xb3b0a0, 0x54546d, 0x2a2a37], 0x7e9cd8),
    community("everforest-dark", "Everforest Dark", true, [0x2d353b, 0x232a2e, 0xd3c6aa, 0xaab5ac, 0x475258, 0x343f44], 0xa7c080),
    community("solarized-dark", "Solarized Dark", true, [0x002b36, 0x073642, 0xeee8d5, 0x9aa8a8, 0x586e75, 0x0b3a46], 0x53a6e0),
    community("monokai-pro", "Monokai Pro", true, [0x2d2a2e, 0x221f22, 0xfcfcfa, 0xb5b0b8, 0x403e41, 0x363337], 0xffd866),
    community("ayu-dark", "Ayu Dark", true, [0x0b0e14, 0x0d1017, 0xbfbdb6, 0x9da3ae, 0x1f2430, 0x1a1f29], 0xe6b450),
    community("ayu-mirage", "Ayu Mirage", true, [0x1f2430, 0x171b24, 0xcccac2, 0x9da3ae, 0x2d3441, 0x242936], 0xffcc66),
    community("github-dark", "GitHub Dark", true, [0x0d1117, 0x161b22, 0xc9d1d9, 0x8b949e, 0x30363d, 0x1f242c], 0x58a6ff),
    community("flexoki-dark", "Flexoki Dark", true, [0x100f0f, 0x1c1b1a, 0xcecdc3, 0x9f9d96, 0x343331, 0x282726], 0x5a94c6),
    community("vesper", "Vesper", true, [0x101010, 0x161616, 0xffffff, 0xa0a0a0, 0x2c2c2c, 0x1f1f1f], 0xffc799),
    // Community light themes.
    community("catppuccin-latte", "Catppuccin Latte", false, [0xeff1f5, 0xe6e9ef, 0x4c4f69, 0x5c5f77, 0xbcc0cc, 0xdce0e8], 0x0a54e8),
    community("tokyo-night-day", "Tokyo Night Day", false, [0xe1e2e7, 0xd5d6db, 0x24325f, 0x49537d, 0xb4b5be, 0xc8cad4], 0x1251a8),
    community("nord-light", "Nord Light", false, [0xeceff4, 0xe5e9f0, 0x2e3440, 0x4c566a, 0xd8dee9, 0xd8dee9], 0x456286),
    community("gruvbox-light", "Gruvbox Light", false, [0xfbf1c7, 0xf2e5bc, 0x3c3836, 0x504945, 0xd5c4a1, 0xebdbb2], 0x84560f),
    community("one-light", "One Light", false, [0xfafafa, 0xf0f0f0, 0x383a42, 0x5f626d, 0xd4d4d4, 0xe5e5e6], 0x1056ef),
    community("rose-pine-dawn", "Rosé Pine Dawn", false, [0xfaf4ed, 0xfffaf3, 0x575279, 0x625e7a, 0xdfdad9, 0xf2e9e1], 0x775e92),
    community("everforest-light", "Everforest Light", false, [0xfdf6e3, 0xf4f0d9, 0x3d4a4f, 0x56656d, 0xe0dcc7, 0xefebd4], 0x616f01),
    community("solarized-light", "Solarized Light", false, [0xfdf6e3, 0xeee8d5, 0x073642, 0x4a6067, 0xd3cbb7, 0xe7e0cd], 0x1c679b),
    community("ayu-light", "Ayu Light", false, [0xfafafa, 0xf3f4f5, 0x5c6166, 0x61666b, 0xd8dbde, 0xeceef0], 0xad5000),
    community("github-light", "GitHub Light", false, [0xffffff, 0xf6f8fa, 0x24292f, 0x57606a, 0xd0d7de, 0xeaeef2], 0x0967d5),
    community("flexoki-light", "Flexoki Light", false, [0xfffcf0, 0xf2f0e5, 0x100f0f, 0x5c5b57, 0xd8d3c3, 0xe6e4d9], 0x346896),
];

pub fn preset(key: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.key == key)
}

pub fn color(rgb: u32) -> Hsla {
    gpui_kit::rgb(rgb).into()
}

/// "1e1f22" (a leading '#' is allowed) or None.
pub fn parse(hex: &str) -> Option<Hsla> {
    let hex = hex.trim().trim_start_matches('#');
    (hex.len() == 6).then(|| u32::from_str_radix(hex, 16).ok()).flatten().map(color)
}

pub fn hex(c: Hsla) -> String {
    let c = Rgba::from(c);
    let b = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    format!("{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b))
}

/// The theme's current base colours, in the order of `ROLES`.
pub fn base_of(t: &Theme) -> [Hsla; 6] {
    [t.background, t.sidebar, t.foreground, t.muted_foreground, t.border, t.accent]
}

/// Pressed and chosen buttons carry a share of the accent: the hover colour
/// alone can hardly be told from the plain one. Call after the accent is set.
pub fn mark_chosen(t: &mut Theme) {
    let chosen = mix(t.colors.secondary, t.colors.primary, 0.3);
    t.colors.secondary_active = chosen;
    t.colors.button_active = chosen;
    t.colors.button_secondary_active = chosen;
}

pub(crate) fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let (a, b) = (a.to_rgb(), b.to_rgb());
    let at = |a: f32, b: f32| a + (b - a) * t;
    Rgba { r: at(a.r, b.r), g: at(a.g, b.g), b: at(a.b, b.b), a: 1. }.into()
}

/// Sets the theme's colours from the six base ones.
pub fn apply(t: &mut Theme, [bg, panel, fg, muted, border, hover]: [Hsla; 6]) {
    t.colors.background = bg;
    t.colors.foreground = fg;
    t.colors.border = border;
    // Edges of fields and empty check boxes: easier to see than plain lines.
    t.colors.input = mix(border, muted, 0.4);
    t.colors.caret = fg;
    t.colors.muted = panel;
    t.colors.muted_foreground = muted;
    t.colors.accent = hover;
    t.colors.accent_foreground = fg;
    t.colors.secondary = panel;
    t.colors.secondary_hover = hover;
    t.colors.secondary_active = hover;
    t.colors.secondary_foreground = fg;
    t.colors.sidebar = panel;
    t.colors.sidebar_foreground = fg;
    t.colors.sidebar_border = border;
    t.colors.sidebar_accent = hover;
    t.colors.sidebar_accent_foreground = fg;
    t.colors.title_bar = panel;
    t.colors.title_bar_border = border;
    t.colors.status_bar = panel;
    t.colors.status_bar_border = border;
    t.colors.tab_bar = panel;
    t.colors.tab = panel;
    t.colors.tab_active = bg;
    t.colors.tab_foreground = muted;
    t.colors.tab_active_foreground = fg;
    t.colors.popover = panel;
    t.colors.popover_foreground = fg;
    t.colors.list = bg;
    t.colors.list_even = bg;
    t.colors.list_hover = hover;
    t.colors.list_head = panel;
    t.colors.table = bg;
    t.colors.table_even = bg;
    t.colors.table_hover = hover;
    t.colors.table_head = panel;
    t.colors.table_head_foreground = muted;
    t.colors.table_row_border = border;
    t.colors.button = panel;
    t.colors.button_hover = hover;
    t.colors.button_active = hover;
    t.colors.button_foreground = fg;
    t.colors.button_secondary = panel;
    t.colors.button_secondary_hover = hover;
    t.colors.button_secondary_active = hover;
    t.colors.button_secondary_foreground = fg;
    t.colors.group_box = panel;
    t.colors.group_box_foreground = fg;
    t.colors.scrollbar_thumb = border;
    t.colors.scrollbar_thumb_hover = muted;
    t.colors.window_border = border;
    t.colors.skeleton = panel;
    t.colors.switch = border;
    t.colors.slider_bar = border;
}

/// A theme file `<config>/FolderFox/themes/*.json`:
/// `{"name": "Nord", "mode": "dark", "colors": {"bg": "#2e3440", ..., "accent": "#88c0d0"}}`.
/// Roles left out come from the default palette of the mode.
#[derive(Clone, Debug, PartialEq)]
pub struct UserTheme {
    pub name: String,
    pub dark: bool,
    /// RGB in the order of `ROLES`.
    pub colors: [u32; 6],
    pub accent: Option<u32>,
    pub states: Option<ThemeStates>,
    /// Optional Design System v2 surface/layout spec.
    pub design: Option<crate::design::style::DesignSpec>,
}

/// Extra roles explicitly supplied by a v1 theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeStates {
    pub raised: u32,
    pub selection: u32,
    pub danger: u32,
}

/// Palette key of a user theme in `appearance.json`.
pub const USER_PREFIX: &str = "user:";

/// Themes found by the last `scan_user`.
static USER: std::sync::RwLock<Vec<UserTheme>> = std::sync::RwLock::new(Vec::new());

pub fn user_dir() -> Option<std::path::PathBuf> {
    crate::util::config_dir().map(|d| d.join("themes"))
}

fn rgb_of(v: &serde_json::Value) -> Result<u32, String> {
    let text = v.as_str().ok_or("color is not a string")?;
    crate::design::style::parse_hex_rgb(text)
}

/// Parses a theme file; Err is a short reason for the settings page.
pub fn parse_theme(text: &str) -> Result<UserTheme, String> {
    if text.len() > crate::design::tokens::MAX_THEME_FILE_BYTES {
        return Err(format!(
            "theme file exceeds {} bytes",
            crate::design::tokens::MAX_THEME_FILE_BYTES
        ));
    }
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if v.get("schema_version").is_some() {
        let (name, tokens) = crate::design::tokens::ThemeFileV1::parse_json(text)?;
        return Ok(UserTheme {
            name,
            dark: tokens.dark,
            colors: tokens.legacy_six(),
            accent: Some(tokens.accent),
            states: Some(ThemeStates { raised: tokens.raised, selection: tokens.selection, danger: tokens.danger }),
            design: None,
        });
    }
    if v.get("design_version").is_some() {
        return parse_theme_v2(&v);
    }
    let name: String = v
        .get("name")
        .and_then(|n| n.as_str())
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or("no \"name\"")?
        .chars()
        .take(40)
        .collect();
    let dark = match v.get("mode").and_then(|m| m.as_str()) {
        Some("dark") => true,
        Some("light") => false,
        _ => return Err("\"mode\" must be dark or light".into()),
    };
    let default = PRESETS.iter().find(|p| p.dark == dark).map(|p| p.colors).unwrap_or([0; 6]);
    let mut colors = default;
    let given = v.get("colors").and_then(|c| c.as_object());
    if let Some(given) = given {
        for (i, (role, _)) in ROLES.iter().enumerate() {
            if let Some(c) = given.get(*role) {
                colors[i] = rgb_of(c)?;
            }
        }
    }
    let accent = match given.and_then(|g| g.get("accent")) {
        Some(c) => Some(rgb_of(c)?),
        None => None,
    };
    Ok(UserTheme { name, dark, colors, accent, states: None, design: None })
}

fn parse_states_value(v: &serde_json::Value) -> Result<ThemeStates, String> {
    let obj = v.as_object().ok_or("invalid \"states\" object")?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "raised" | "selection" | "danger") {
            return Err(format!("unknown states field \"{key}\""));
        }
    }
    let color = |key: &str| -> Result<u32, String> {
        let value = obj.get(key).ok_or_else(|| format!("missing states.{key}"))?;
        rgb_of(value)
    };
    Ok(ThemeStates {
        raised: color("raised")?,
        selection: color("selection")?,
        danger: color("danger")?,
    })
}

/// Parses Theme Schema v2 (`"design_version": 2`).
fn parse_theme_v2(v: &serde_json::Value) -> Result<UserTheme, String> {
    if v.get("design_version").and_then(|d| d.as_u64())
        != Some(u64::from(crate::design::style::DESIGN_VERSION))
    {
        return Err("unsupported design_version".into());
    }
    let obj = v.as_object().ok_or("theme json must be an object")?;
    const ALLOWED: &[&str] =
        &["design_version", "name", "author", "mode", "colors", "surface", "layout", "states"];
    for key in obj.keys() {
        if !ALLOWED.contains(&key.as_str()) {
            return Err(format!("unknown theme field \"{key}\""));
        }
    }
    let raw_name = obj.get("name").and_then(|n| n.as_str()).ok_or("no \"name\"")?;
    let name = raw_name.trim();
    let name_chars = name.chars().count();
    if name_chars == 0 || name_chars > 40 || name.chars().any(|c| c.is_control()) {
        return Err("theme name must be 1..=40 characters without control characters".into());
    }
    let dark = match obj.get("mode").and_then(|m| m.as_str()) {
        Some("dark") => true,
        Some("light") => false,
        _ => return Err("\"mode\" must be dark or light".into()),
    };
    let given = obj.get("colors").and_then(|c| c.as_object()).ok_or("no \"colors\"")?;
    for key in given.keys() {
        if key != "accent" && !ROLES.iter().any(|(role, _)| *role == key.as_str()) {
            return Err(format!("unknown color role \"{key}\""));
        }
    }
    let default = PRESETS.iter().find(|p| p.dark == dark).map(|p| p.colors).unwrap_or([0; 6]);
    let mut colors = default;
    for (i, (role, _)) in ROLES.iter().enumerate() {
        if let Some(c) = given.get(*role) {
            colors[i] = rgb_of(c)?;
        }
    }
    let accent = match given.get("accent") {
        Some(c) => Some(rgb_of(c)?),
        None => None,
    };
    let surface = match obj.get("surface") {
        None | Some(serde_json::Value::Null) => None,
        Some(val) => Some(
            serde_json::from_value::<crate::design::style::DesignSurface>(val.clone())
                .map_err(|e| format!("invalid surface: {e}"))?,
        ),
    };
    let layout = match obj.get("layout") {
        None | Some(serde_json::Value::Null) => None,
        Some(val) => Some(
            serde_json::from_value::<crate::design::style::DesignLayout>(val.clone())
                .map_err(|e| format!("invalid layout: {e}"))?,
        ),
    };
    let states = match obj.get("states") {
        None | Some(serde_json::Value::Null) => None,
        Some(val) => Some(parse_states_value(val)?),
    };
    let design_spec = crate::design::style::DesignSpec { surface, layout };
    design_spec.validate()?;
    Ok(UserTheme {
        name: name.to_string(),
        dark,
        colors,
        accent,
        states,
        design: (!design_spec.is_empty()).then_some(design_spec),
    })
}

/// Maximum size of a text theme file read from disk.
const MAX_THEME_TEXT: u64 = 256 * 1024;
/// Maximum size of a Telegram `.tdesktop-theme` archive read from disk.
const MAX_THEME_ARCHIVE: u64 = 32 * 1024 * 1024;

fn hex_rgb(text: &str) -> Result<u32, String> {
    let hex = text.trim().trim_start_matches('#');
    if (hex.len() != 6 && hex.len() != 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("bad color {text:?}"));
    }
    u32::from_str_radix(&hex[..6], 16).map_err(|_| format!("bad color {text:?}"))
}

fn blend_u32(a: u32, b: u32, t: f32) -> u32 {
    rgb_u32(mix(color(a), color(b), t))
}

fn clean_name(raw: &str) -> Result<String, String> {
    let name: String = raw.trim().chars().take(40).collect();
    if name.is_empty() {
        Err("theme has no name".into())
    } else {
        Ok(name)
    }
}

/// Builds a theme from whatever roles were found, deriving safe fallbacks.
fn fill_theme(name: String, dark: bool, given: [Option<u32>; 6], accent: Option<u32>) -> UserTheme {
    let defaults = PRESETS
        .iter()
        .find(|p| p.dark == dark && !p.community)
        .map(|p| p.colors)
        .unwrap_or([0x1e1e1e, 0x2a2a2a, 0xeeeeee, 0xaaaaaa, 0x444444, 0x333333]);
    let toward = if dark { 0xffffff } else { 0x000000 };
    let bg = given[0].unwrap_or(defaults[0]);
    let mut panel = given[1].unwrap_or_else(|| blend_u32(bg, toward, 0.05));
    if panel == bg {
        panel = blend_u32(bg, toward, 0.09);
    }
    let fg = given[2].unwrap_or(defaults[2]);
    let muted = given[3].unwrap_or_else(|| blend_u32(fg, bg, 0.25));
    let border = given[4].unwrap_or_else(|| blend_u32(panel, fg, 0.18));
    let mut hover = given[5].unwrap_or_else(|| blend_u32(panel, fg, 0.07));
    if hover == bg || hover == panel {
        hover = blend_u32(panel, fg, 0.14);
    }
    if hover == bg || hover == panel {
        hover = defaults[5];
    }
    UserTheme {
        name,
        dark,
        colors: [bg, panel, fg, muted, border, hover],
        accent,
        states: None,
        design: None,
    }
}

fn style_color(style: &serde_json::Map<String, serde_json::Value>, key: &str) -> Result<Option<u32>, String> {
    match style.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(hex_rgb(s)?)),
        Some(_) => Err("color is not a string".into()),
    }
}

/// Parses a Zed JSON theme file (one or several themes in `"themes"`).
pub fn parse_zed_themes(text: &str) -> Result<Vec<UserTheme>, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let list = v.get("themes").and_then(|t| t.as_array()).ok_or("no \"themes\" array")?;
    if list.is_empty() {
        return Err("no themes in file".into());
    }
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let raw_name = item
            .get("name")
            .and_then(|n| n.as_str())
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or("no \"name\"")?;
        let name = clean_name(raw_name)?;
        let style = item.get("style").and_then(|s| s.as_object()).ok_or("theme has no \"style\"")?;
        let bg = style_color(style, "background")?;
        let panel = match style_color(style, "surface.background")? {
            Some(c) => Some(c),
            None => match style_color(style, "panel.background")? {
                Some(c) => Some(c),
                None => style_color(style, "elevated_surface.background")?,
            },
        };
        let fg = style_color(style, "text")?;
        let muted = style_color(style, "text.muted")?;
        let border = style_color(style, "border")?;
        let hover = style_color(style, "element.hover")?;
        let accent = match style_color(style, "text.accent")? {
            Some(c) => Some(c),
            None => style_color(style, "element.selected")?,
        };
        let dark = match item.get("appearance").and_then(|a| a.as_str()) {
            Some("dark") => true,
            Some("light") => false,
            Some(_) => return Err("appearance must be dark or light".into()),
            None => bg.map(|b| crate::design::tokens::relative_luminance(b) < 0.5).unwrap_or(true),
        };
        out.push(fill_theme(name, dark, [bg, panel, fg, muted, border, hover], accent));
    }
    Ok(out)
}

fn strip_palette_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let (mut block, mut line) = (false, false);
    while let Some(c) = chars.next() {
        if block {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                block = false;
            }
            continue;
        }
        if line {
            if c == '\n' {
                line = false;
                out.push(c);
            }
            continue;
        }
        if c == '/' {
            match chars.peek().copied() {
                Some('/') => {
                    chars.next();
                    line = true;
                    continue;
                }
                Some('*') => {
                    chars.next();
                    block = true;
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
    }
    out
}

fn parse_palette_entries(text: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let clean = strip_palette_comments(text);
    for stmt in clean.split(';') {
        let stmt = stmt.trim();
        if stmt.is_empty() {
            continue;
        }
        if let Some((k, v)) = stmt.split_once(':') {
            let (k, v) = (k.trim(), v.trim());
            if !k.is_empty() && !v.is_empty() {
                map.insert(k.to_string(), v.to_string());
            }
        }
    }
    map
}

fn resolve_palette(
    map: &std::collections::HashMap<String, String>,
    key: &str,
    stack: &mut Vec<String>,
) -> Option<u32> {
    let value = map.get(key)?.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(rgb) = hex_rgb(value) {
        return Some(rgb);
    }
    if value.starts_with('#') || stack.len() >= 32 || stack.iter().any(|k| k == key) {
        return None;
    }
    if !value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return None;
    }
    stack.push(key.to_string());
    let out = resolve_palette(map, value, stack);
    stack.pop();
    out
}

fn pick_palette(map: &std::collections::HashMap<String, String>, keys: &[&str]) -> Option<u32> {
    for k in keys {
        if map.contains_key(*k) {
            let mut stack = Vec::new();
            if let Some(c) = resolve_palette(map, k, &mut stack) {
                return Some(c);
            }
        }
    }
    None
}

/// Parses a Telegram Desktop `.tdesktop-palette` / `colors.tdesktop-theme` text.
pub fn parse_tdesktop_palette(name: &str, text: &str) -> Result<UserTheme, String> {
    let name = clean_name(name)?;
    let map = parse_palette_entries(text);
    if map.is_empty() {
        return Err("no colors in palette".into());
    }
    let bg = pick_palette(&map, &["windowBg", "dialogsBg"]);
    let dark = bg.map(|c| crate::design::tokens::relative_luminance(c) < 0.5).unwrap_or(true);
    let panel = pick_palette(&map, &["dialogsBg", "sideBarBg", "titleBg"]);
    let fg = pick_palette(&map, &["windowFg", "dialogsNameFg"]);
    let muted = pick_palette(&map, &["windowSubTextFg", "dialogsTextFg"]);
    let border = pick_palette(&map, &["dialogsDividerFg", "shadowFg", "windowBgRipple"]);
    let hover = pick_palette(&map, &["windowBgOver", "dialogsBgOver"]);
    let accent = pick_palette(&map, &["windowActiveTextFg", "activeButtonBg", "dialogsBgActive"]);
    if [bg, panel, fg, muted, border, hover, accent].iter().all(|c| c.is_none()) {
        return Err("no known colors".into());
    }
    Ok(fill_theme(name, dark, [bg, panel, fg, muted, border, hover], accent))
}

/// Parses a Telegram Desktop `.tdesktop-theme` ZIP archive (only its small
/// colours text file is read; wallpapers are skipped).
pub fn parse_tdesktop_theme_zip(name: &str, bytes: &[u8]) -> Result<UserTheme, String> {
    use std::io::Read as _;
    const MAX_TEXT: u64 = 2 * 1024 * 1024;
    let mut arc = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let (mut theme_idx, mut palette_idx) = (None, None);
    for i in 0..arc.len() {
        let entry = arc.by_index(i).map_err(|e| e.to_string())?;
        let path = entry.name().map_err(|e| e.to_string())?.replace('\\', "/");
        let base = path.rsplit('/').next().unwrap_or(&path).to_ascii_lowercase();
        if base == "colors.tdesktop-theme" {
            theme_idx = Some(i);
            break;
        }
        if palette_idx.is_none() && base.ends_with(".tdesktop-palette") {
            palette_idx = Some(i);
        }
    }
    let idx = theme_idx.or(palette_idx).ok_or("no colors file in theme archive")?;
    let entry = arc.by_index(idx).map_err(|e| e.to_string())?;
    if entry.size() > MAX_TEXT {
        return Err("colors file is too large".into());
    }
    let mut buf = Vec::new();
    entry.take(MAX_TEXT + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    if buf.len() as u64 > MAX_TEXT {
        return Err("colors file is too large".into());
    }
    let text = String::from_utf8_lossy(&buf);
    parse_tdesktop_palette(name, &text)
}

/// Parses a Telegram Android `.attheme` file (`key=signed_i32_argb` lines).
pub fn parse_attheme(name: &str, text: &str) -> Result<UserTheme, String> {
    let name = clean_name(name)?;
    let mut map: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let key = k.trim();
        let v = v.trim().trim_end_matches(';').trim();
        let token = v.split_whitespace().next().unwrap_or("");
        let argb = match token.parse::<i32>() {
            Ok(n) => n as u32,
            Err(_) => match token.parse::<u32>() {
                Ok(n) => n,
                Err(_) => continue,
            },
        };
        if !key.is_empty() {
            map.insert(key.to_string(), argb & 0x00ff_ffff);
        }
    }
    let pick = |keys: &[&str]| keys.iter().find_map(|k| map.get(*k).copied());
    let bg = pick(&["windowBackgroundWhite"]);
    let dark = bg.map(|c| crate::design::tokens::relative_luminance(c) < 0.5).unwrap_or(true);
    let panel = pick(&["windowBackgroundGray", "actionBarDefault"]);
    let fg = pick(&["windowBackgroundWhiteBlackText"]);
    let muted = pick(&["windowBackgroundWhiteGrayText"]);
    let border = pick(&["divider"]);
    let hover = pick(&["listSelectorSDK21"]);
    let accent = pick(&["windowBackgroundWhiteBlueText4", "actionBarDefault"]);
    if [bg, panel, fg, muted, border, hover, accent].iter().all(|c| c.is_none()) {
        return Err("no known Android theme colors".into());
    }
    Ok(fill_theme(name, dark, [bg, panel, fg, muted, border, hover], accent))
}

fn parse_json_themes(text: &str) -> Result<Vec<UserTheme>, String> {
    match parse_theme(text) {
        Ok(t) => Ok(vec![t]),
        Err(native) => match parse_zed_themes(text) {
            Ok(list) if !list.is_empty() => Ok(list),
            Ok(_) => Err(native),
            Err(zed) => Err(if text.contains("\"themes\"") { zed } else { native }),
        },
    }
}

fn read_text_limited(path: &std::path::Path, max: u64) -> Result<String, String> {
    let bytes = crate::util::read_limited(path, max)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn parse_theme_path(path: &std::path::Path, ext: &str, stem: &str) -> Result<Vec<UserTheme>, String> {
    match ext {
        "json" => {
            let text = read_text_limited(path, crate::design::tokens::MAX_THEME_FILE_BYTES as u64)?;
            parse_json_themes(&text)
        }
        "tdesktop-palette" => {
            let text = read_text_limited(path, MAX_THEME_TEXT)?;
            parse_tdesktop_palette(stem, &text).map(|t| vec![t])
        }
        "attheme" => {
            let text = read_text_limited(path, MAX_THEME_TEXT)?;
            parse_attheme(stem, &text).map(|t| vec![t])
        }
        "tdesktop-theme" => {
            let bytes = crate::util::read_limited(path, MAX_THEME_ARCHIVE)?;
            parse_tdesktop_theme_zip(stem, &bytes).map(|t| vec![t])
        }
        _ => Err("unsupported theme file".into()),
    }
}

/// Reads the themes folder into the list `user_themes` returns; the result is
/// one short line per invalid file.
pub fn scan_user() -> Vec<String> {
    let (mut found, mut errors) = (Vec::<UserTheme>::new(), Vec::new());
    if let Some(entries) = user_dir().and_then(|d| std::fs::read_dir(d).ok()) {
        for e in entries.flatten().take(200) {
            let path = e.path();
            let ext = path.extension().map(|x| x.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            if !matches!(ext.as_str(), "json" | "tdesktop-theme" | "tdesktop-palette" | "attheme") {
                continue;
            }
            let fname = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Theme");
            match parse_theme_path(&path, &ext, stem) {
                Ok(list) => {
                    for t in list {
                        if found.iter().any(|f| f.name == t.name && f.dark == t.dark) {
                            errors.push(format!("{fname}: duplicate name"));
                        } else {
                            found.push(t);
                        }
                    }
                }
                Err(why) => errors.push(format!("{fname}: {why}")),
            }
        }
    }
    found.sort_by_key(|a| a.name.to_lowercase());
    errors.sort();
    if let Ok(mut u) = USER.write() {
        *u = found;
    }
    errors
}

fn default_accent(dark: bool) -> u32 {
    if dark { 0x3b82f6 } else { 0x2563eb }
}

fn save_imported(dir: &std::path::Path, theme: &UserTheme) -> Result<UserTheme, String> {
    let mut t = theme.clone();
    let mut name = t.name.clone();
    let mut n = 1;
    let path = loop {
        let path = dir.join(format!("{}.json", file_stem(&name)));
        if !path.exists() {
            t.name = name;
            break path;
        }
        let same = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| parse_theme(&s).ok())
            .is_some_and(|e| e.name == t.name && e.dark == t.dark);
        if same {
            t.name = name;
            break path;
        }
        n += 1;
        if n > 99 {
            return Err("too many themes with the same name".into());
        }
        let base: String = t.name.chars().take(36).collect();
        name = format!("{base} ({n})");
    };
    let json = theme_json(&t);
    crate::util::write_bytes_atomic(&path, json.as_bytes(), false).map_err(|e| e.to_string())?;
    Ok(t)
}

/// Parses a FolderFox JSON theme string from the online catalog, saves it into
/// `catalog-<id>.json` without ever overwriting an unrelated local user theme,
/// and rescans the user themes folder.
pub fn install_catalog_json(
    json: &str,
    catalog_id: &str,
    expected_dark: bool,
    expected_colors: [u32; 6],
    expected_accent: u32,
) -> Result<UserTheme, String> {
    let mut parsed = parse_theme(json)?;
    if parsed.dark != expected_dark
        || parsed.colors != expected_colors
        || parsed.accent.is_none_or(|a| a != expected_accent)
    {
        return Err(crate::i18n::tr("палитра файла не совпадает с карточкой каталога").into());
    }
    if parsed.accent.is_none() {
        parsed.accent = Some(expected_accent);
    }
    let dir = user_dir().ok_or("no config dir")?;
    let slug = file_stem(catalog_id);
    let path = dir.join(format!("catalog-{slug}.json"));
    // If a different local file already uses the same (name, dark), keep both distinct.
    let existing_conflict = USER
        .read()
        .ok()
        .is_some_and(|u| u.iter().any(|t| t.dark == parsed.dark && t.name == parsed.name))
        && !path.exists();
    if existing_conflict {
        let base: String = parsed.name.chars().take(28).collect();
        parsed.name = format!("{base} (catalog)");
    }
    let out = theme_json(&parsed);
    crate::util::write_bytes_atomic(&path, out.as_bytes(), false).map_err(|e| e.to_string())?;
    let _ = scan_user();
    Ok(parsed)
}

/// Imports a `.json` (FolderFox or Zed), `.tdesktop-theme`, `.tdesktop-palette`
/// or `.attheme` file into the user themes folder and rescans it.
pub fn import_file(path: &std::path::Path) -> Result<Vec<UserTheme>, String> {
    let ext = path.extension().map(|x| x.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let stem = path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.trim().is_empty()).unwrap_or("Theme");
    let parsed = parse_theme_path(path, &ext, stem)?;
    let dir = user_dir().ok_or("no config dir")?;
    let mut written = Vec::new();
    for theme in &parsed {
        written.push(save_imported(&dir, theme)?);
    }
    let _ = scan_user();
    Ok(written)
}

/// User themes of a mode, from the last scan.
pub fn user_themes(dark: bool) -> Vec<UserTheme> {
    USER.read().map(|u| u.iter().filter(|t| t.dark == dark).cloned().collect()).unwrap_or_default()
}

pub fn user_theme(name: &str, dark: bool) -> Option<UserTheme> {
    USER.read().ok()?.iter().find(|t| t.dark == dark && t.name == name).cloned()
}

/// File-name-safe form of a theme name.
fn file_stem(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' { c } else { '_' }).collect();
    let s = s.trim().to_string();
    if s.is_empty() { "theme".into() } else { s }
}

fn states_json(states: ThemeStates) -> serde_json::Value {
    serde_json::json!({
        "raised": format!("#{:06x}", states.raised),
        "selection": format!("#{:06x}", states.selection),
        "danger": format!("#{:06x}", states.danger),
    })
}

fn colors_json(colors: [u32; 6], accent: u32) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (i, (role, _)) in ROLES.iter().enumerate() {
        map.insert((*role).to_string(), format!("#{:06x}", colors[i]).into());
    }
    map.insert("accent".into(), format!("#{accent:06x}").into());
    serde_json::Value::Object(map)
}

/// Serializes a theme for disk or submission (Theme Schema v2 when a design
/// spec is present, ThemeFileV1 when explicit states are exported, otherwise
/// the compact v0.8-compatible name/mode/colors object).
pub fn theme_to_json_value(theme: &UserTheme, author: Option<&str>) -> serde_json::Value {
    let accent = theme.accent.unwrap_or_else(|| default_accent(theme.dark));
    let mode = if theme.dark { "dark" } else { "light" };
    if let Some(design) = theme.design.as_ref().filter(|d| !d.is_empty()) {
        let mut map = serde_json::Map::new();
        map.insert("design_version".into(), crate::design::style::DESIGN_VERSION.into());
        map.insert("name".into(), theme.name.as_str().into());
        if let Some(author) = author.filter(|a| !a.is_empty()) {
            map.insert("author".into(), author.into());
        }
        map.insert("mode".into(), mode.into());
        map.insert("colors".into(), colors_json(theme.colors, accent));
        if let Some(surface) = &design.surface {
            if let Ok(value) = serde_json::to_value(surface) {
                map.insert("surface".into(), value);
            }
        }
        if let Some(layout) = &design.layout {
            if let Ok(value) = serde_json::to_value(layout) {
                map.insert("layout".into(), value);
            }
        }
        if let Some(states) = theme.states {
            map.insert("states".into(), states_json(states));
        }
        return serde_json::Value::Object(map);
    }
    if author.is_none() && let Some(states) = theme.states {
        let hex = |rgb: u32| format!("#{rgb:06x}");
        let [bg, panel, fg, muted, border, hover] = theme.colors;
        let file = crate::design::tokens::ThemeFileV1 {
            schema_version: crate::design::tokens::THEME_SCHEMA_VERSION,
            name: theme.name.clone(),
            dark: theme.dark,
            canvas: hex(bg),
            surface: hex(panel),
            raised: hex(states.raised),
            border: hex(border),
            text: hex(fg),
            muted: hex(muted),
            accent: hex(accent),
            selection: hex(states.selection),
            danger: hex(states.danger),
            hover: Some(hex(hover)),
        };
        return serde_json::to_value(file).unwrap_or(serde_json::Value::Null);
    }
    let mut map = serde_json::Map::new();
    map.insert("name".into(), theme.name.as_str().into());
    if let Some(author) = author.filter(|a| !a.is_empty()) {
        map.insert("author".into(), author.into());
    }
    map.insert("mode".into(), mode.into());
    map.insert("colors".into(), colors_json(theme.colors, accent));
    serde_json::Value::Object(map)
}

/// The JSON of a theme file.
fn theme_json(theme: &UserTheme) -> String {
    serde_json::to_string_pretty(&theme_to_json_value(theme, None)).unwrap_or_default()
}

/// Writes the theme to `themes/<name>.json`; returns the file.
pub fn export(
    name: &str,
    dark: bool,
    colors: [u32; 6],
    accent: u32,
    states: Option<ThemeStates>,
    design: Option<crate::design::style::DesignSpec>,
) -> Result<std::path::PathBuf, String> {
    let name = name.trim();
    let chars = name.chars().count();
    if chars == 0 || chars > 40 || name.chars().any(|c| c.is_control()) {
        return Err("theme name must be 1..=40 characters".into());
    }
    let design = design.filter(|d| !d.is_empty());
    if let Some(d) = &design {
        d.validate()?;
    }
    let dir = user_dir().ok_or("no config dir")?;
    let path = dir.join(format!("{}.json", file_stem(name)));
    let theme = UserTheme {
        name: name.to_string(),
        dark,
        colors,
        accent: Some(accent),
        states,
        design,
    };
    let json = theme_json(&theme);
    crate::util::write_bytes_atomic(&path, json.as_bytes(), false).map_err(|e| e.to_string())?;
    Ok(path)
}

fn legacy_preset(key: &str, dark: bool) -> Option<&'static Preset> {
    LEGACY_PRESETS.iter().find(|p| p.key == key && p.dark == dark)
}

/// Migrates a palette key that is no longer built in into a user theme file
/// (`migrated-<key>.json`) and returns its new `user:<name>` palette key.
/// Returns `None` when `key` is still built in or unknown for this mode.
pub fn migrate_legacy_preset(key: &str, dark: bool) -> Option<String> {
    let dir = user_dir()?;
    migrate_legacy_preset_in(&dir, key, dark)
}

/// Same as [`migrate_legacy_preset`] but writes into `dir` (testable).
///
/// Never overwrites an existing theme file: if an identical migrated/user theme
/// already exists in `dir`, reuses its name; if another user theme already uses
/// the preset name in the same mode, picks a disambiguated name and creates a
/// brand-new file exclusively (`create_new(true)`).
pub fn migrate_legacy_preset_in(dir: &std::path::Path, key: &str, dark: bool) -> Option<String> {
    if preset(key).is_some() {
        return None;
    }
    let preset = legacy_preset(key, dark)?;
    std::fs::create_dir_all(dir).ok()?;

    // Inspect ALL existing user theme files (JSON, Telegram Desktop, Android)
    // in `dir` to reuse an identical palette or avoid colliding with a user's
    // own theme of the same name.
    let mut existing_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten().take(200) {
            let p = entry.path();
            let ext = p
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !matches!(ext.as_str(), "json" | "tdesktop-theme" | "tdesktop-palette" | "attheme") {
                continue;
            }
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("Theme");
            if let Ok(list) = parse_theme_path(&p, &ext, stem) {
                for t in list {
                    if t.dark == preset.dark {
                        if t.colors == preset.colors
                            && t.accent == preset.accent
                            && t.states.is_none()
                            && t.design.is_none()
                        {
                            return Some(format!("{USER_PREFIX}{}", t.name));
                        }
                        existing_names.insert(t.name);
                    }
                }
            }
        }
    }

    let mut chosen_name = preset.name.to_string();
    if existing_names.contains(&chosen_name) {
        let base: String = preset.name.chars().take(28).collect();
        let mut candidate = format!("{base} (migrated)");
        let mut idx = 2usize;
        while existing_names.contains(&candidate) {
            if idx > 99 {
                return None;
            }
            let short: String = preset.name.chars().take(24).collect();
            candidate = format!("{short} (migrated {idx})");
            idx += 1;
        }
        chosen_name = candidate;
    }

    let theme = UserTheme {
        name: chosen_name.clone(),
        dark: preset.dark,
        colors: preset.colors,
        accent: preset.accent,
        states: None,
        design: None,
    };
    let slug: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let slug = if slug.is_empty() { "theme".to_string() } else { slug };
    let json = theme_json(&theme);

    for attempt in 0..100usize {
        let file_name = if attempt == 0 {
            format!("migrated-{slug}.json")
        } else {
            format!("migrated-{slug}-{}.json", attempt + 1)
        };
        let path = dir.join(file_name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                use std::io::Write as _;
                if file.write_all(json.as_bytes()).is_ok() {
                    let _ = file.sync_data();
                    return Some(format!("{USER_PREFIX}{chosen_name}"));
                }
                let _ = std::fs::remove_file(&path);
                return None;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// A free "Моя тема N" for the mode.
pub fn next_name() -> String {
    let all: Vec<String> = [true, false].iter().flat_map(|d| user_themes(*d)).map(|t| t.name).collect();
    (1..).map(|n| format!("{} {n}", crate::i18n::tr("Моя тема"))).find(|n| !all.contains(n)).unwrap_or_default()
}

/// Rgb of a colour as 0xRRGGBB.
pub fn rgb_u32(c: Hsla) -> u32 {
    let c = Rgba::from(c);
    let b = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    b(c.r) << 16 | b(c.g) << 8 | b(c.b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_presets() -> impl Iterator<Item = &'static Preset> {
        PRESETS.iter().chain(LEGACY_PRESETS.iter())
    }

    #[test]
    fn hex_roundtrip() {
        for p in all_presets() {
            for c in p.colors {
                assert_eq!(hex(color(c)), format!("{c:06x}"), "{}", p.key);
            }
        }
        assert_eq!(parse("#FF8000").map(hex).as_deref(), Some("ff8000"));
        assert!(parse("12345").is_none() && parse("zzzzzz").is_none());
    }

    #[test]
    fn muted_text_reads_on_every_surface() {
        // Dimmed text on the background, the panel and the hover colour of
        // every preset: WCAG AA for normal text, no rounding.
        for p in all_presets() {
            let [bg, panel, _, muted, _, hover] = p.colors;
            for (surface, what) in [(bg, "background"), (panel, "panel"), (hover, "hover")] {
                let r = crate::design::tokens::contrast_ratio(muted, surface);
                assert!(r >= 4.5, "{}: muted on {what} is {r:.2}", p.key);
            }
        }
    }

    #[test]
    fn all_themes_meet_wcag_aa_accent_contrast() {
        let fallback = crate::design::tokens::DesignTokens::CARBON.accent;
        for p in all_presets() {
            let accent = p.accent.unwrap_or(fallback);
            let target = if matches!(p.key, "contrast" | "contrast-dark") { 7.0 } else { 4.5 };
            for (surface, what) in [
                (p.colors[0], "background"),
                (p.colors[1], "surface"),
                (p.colors[5], "hover"),
            ] {
                let r = crate::design::tokens::contrast_ratio(accent, surface);
                assert!(
                    r >= target,
                    "{}: accent {accent:06x} on {what} {surface:06x} is {r:.2} (need {target:.1})",
                    p.key
                );
            }
            assert!(p.accent.is_some(), "{} has no accent", p.key);
        }
    }

    #[test]
    fn preset_keys_are_unique() {
        let mut keys: Vec<_> = all_presets().map(|p| p.key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), PRESETS.len() + LEGACY_PRESETS.len());
        assert_eq!(PRESETS.len(), 4);
        assert!(PRESETS.iter().all(|p| !p.community));
        assert!(PRESETS.iter().any(|p| p.key == "contrast-dark" && p.dark));
        assert!(LEGACY_PRESETS.len() == 41);
    }

    #[test]
    fn user_theme_json() {
        let t = parse_theme(r##"{"name":"Nord","mode":"dark","colors":{"bg":"#2e3440","fg":"eceff4","accent":"#88c0d0"}}"##).unwrap();
        assert_eq!((t.name.as_str(), t.dark, t.colors[0], t.colors[2], t.accent), ("Nord", true, 0x2e3440, 0xeceff4, Some(0x88c0d0)));
        // Missing roles come from the default dark preset.
        assert_eq!(t.colors[1], PRESETS.iter().find(|p| p.dark).unwrap().colors[1]);
        let light = parse_theme(r#"{"name":"L","mode":"light"}"#).unwrap();
        assert!(!light.dark && light.accent.is_none());
    }

    #[test]
    fn invalid_theme_json() {
        assert!(parse_theme("not json").is_err());
        assert!(parse_theme(r#"{"mode":"dark"}"#).is_err());
        assert!(parse_theme(r#"{"name":"A","mode":"grey"}"#).is_err());
        assert!(parse_theme(r##"{"name":"A","mode":"dark","colors":{"bg":"#12"}}"##).is_err());
        assert!(parse_theme(r#"{"name":"A","mode":"dark","colors":{"bg":5}}"#).is_err());
    }

    #[test]
    fn exported_theme_parses_back() {
        let colors = PRESETS[0].colors;
        let theme = UserTheme {
            name: "My".into(),
            dark: true,
            colors,
            accent: Some(0x112233),
            states: None,
            design: None,
        };
        let t = parse_theme(&theme_json(&theme)).unwrap();
        assert_eq!((t.colors, t.accent, t.name.as_str()), (colors, Some(0x112233), "My"));
        assert_eq!(file_stem("a/b:c"), "a_b_c");
    }

    #[test]
    fn all_presets_have_readable_foreground() {
        for p in all_presets() {
            let [bg, panel, fg, _, _, hover] = p.colors;
            for (surface, what) in [(bg, "background"), (panel, "panel"), (hover, "hover")] {
                let r = crate::design::tokens::contrast_ratio(fg, surface);
                assert!(r >= 4.5, "{}: fg on {what} is {r:.2}", p.key);
            }
            assert!(bg != panel && panel != hover && bg != hover, "{}: surfaces are not distinct", p.key);
        }
        assert!(LEGACY_PRESETS.iter().any(|p| p.community && p.dark));
        assert!(LEGACY_PRESETS.iter().any(|p| p.community && !p.dark));
    }

    #[test]
    fn zed_json_imports_dark_and_light_themes() {
        let text = r##"{
            "themes": [
                {"name":"Zed Dark","appearance":"dark","style":{
                    "background":"#1e1e2e","surface.background":"#181825","text":"#cdd6f4",
                    "text.muted":"#a6adc8","border":"#45475a","element.hover":"#313244","text.accent":"#89b4fa"
                }},
                {"name":"Zed Light","appearance":"light","style":{
                    "background":"#fafafa","panel.background":"#f0f0f0ff","text":"#383a42",
                    "text.muted":"#5f626d","border":"#d4d4d4","element.hover":"#e5e5e6","element.selected":"#4078f2"
                }},
                {"name":"Minimal","appearance":"dark","style":{"background":"#101010"}}
            ]
        }"##;
        let list = parse_zed_themes(text).unwrap();
        assert_eq!(list.len(), 3);
        assert!(list[0].dark && !list[1].dark && list[2].dark);
        assert_eq!(list[0].colors, [0x1e1e2e, 0x181825, 0xcdd6f4, 0xa6adc8, 0x45475a, 0x313244]);
        assert_eq!(list[0].accent, Some(0x89b4fa));
        assert_eq!(list[1].colors[1], 0xf0f0f0);
        assert_eq!(list[1].accent, Some(0x4078f2));
        assert_eq!(list[2].colors[0], 0x101010);
        assert_ne!(list[2].colors[1], list[2].colors[0]);
        assert_eq!(list[2].accent, None);
        assert!(parse_zed_themes(r#"{"themes":[]}"#).is_err());
        assert!(parse_zed_themes(r#"{"themes":[{"name":"A","appearance":"grey","style":{}}]}"#).is_err());
    }

    #[test]
    fn tdesktop_palette_imports_hex_refs_and_cycles() {
        let text = r#"
            // line comment
            windowBg: #1c2733;
            dialogsBg: base;
            sideBarBg: #202b36;
            base: #17212b;
            windowFg: #ffffff;
            windowSubTextFg: #a0b0c0;
            dialogsDividerFg: #2f3b47;
            windowBgOver: #202b36aa;
            windowActiveTextFg: accent;
            accent: #5288c1;
            loopA: loopB;
            loopB: loopA;
            /* windowBg: #000000; */
        "#;
        let t = parse_tdesktop_palette("Telegram Dark", text).unwrap();
        assert!(t.dark);
        assert_eq!(t.colors[0], 0x1c2733);
        assert_eq!(t.colors[1], 0x17212b);
        assert_eq!(t.colors[2], 0xffffff);
        assert_eq!(t.colors[3], 0xa0b0c0);
        assert_eq!(t.colors[4], 0x2f3b47);
        assert_eq!(t.colors[5], 0x202b36);
        assert_eq!(t.accent, Some(0x5288c1));

        let light = parse_tdesktop_palette(
            "Telegram Light",
            "windowBg: #f5f5f5; windowFg: #111111; windowSubTextFg: #555555;",
        )
        .unwrap();
        assert!(!light.dark && light.colors[0] == 0xf5f5f5 && light.colors[2] == 0x111111);

        let cyclic = parse_tdesktop_palette(
            "Cycle",
            "windowBg: #101010; windowFg: loopA; loopA: loopB; loopB: loopA;",
        )
        .unwrap();
        assert_eq!(cyclic.colors[0], 0x101010);
        assert!(parse_tdesktop_palette("Empty", "just: nothing;").is_err());
    }

    #[test]
    fn tdesktop_theme_zip_reads_colors_only() {
        use std::io::Write as _;
        let make = |entries: &[(&str, &[u8])]| {
            let mut cursor = std::io::Cursor::new(Vec::new());
            {
                let mut w = zip::ZipWriter::new(&mut cursor);
                let opts = zip::write::SimpleFileOptions::default();
                for (name, bytes) in entries {
                    w.start_file(*name, opts).unwrap();
                    w.write_all(bytes).unwrap();
                }
                w.finish().unwrap();
            }
            cursor.into_inner()
        };
        let colors = b"windowBg: #101820; dialogsBg: #0c1218; windowFg: #f0f0f0; \
            windowSubTextFg: #b0b8c0; windowBgOver: #1a2430; windowActiveTextFg: #58a6ff;";
        let bytes = make(&[("background.jpg", &[0u8; 4096]), ("colors.tdesktop-theme", colors)]);
        let t = parse_tdesktop_theme_zip("Telegram Night", &bytes).unwrap();
        assert_eq!(t.name, "Telegram Night");
        assert!(t.dark);
        assert_eq!(t.colors[0], 0x101820);
        assert_eq!(t.colors[1], 0x0c1218);
        assert_eq!(t.colors[2], 0xf0f0f0);
        assert_eq!(t.colors[3], 0xb0b8c0);
        assert_eq!(t.colors[5], 0x1a2430);
        assert_eq!(t.accent, Some(0x58a6ff));

        let palette = make(&[("colors.tdesktop-palette", b"windowBg: #fafafa; windowFg: #111111;")]);
        let t = parse_tdesktop_theme_zip("Telegram Day", &palette).unwrap();
        assert!(!t.dark && t.colors[0] == 0xfafafa);
        assert!(parse_tdesktop_theme_zip("Empty", &make(&[("readme.txt", b"x")])).is_err());
    }

    #[test]
    fn attheme_imports_signed_argb_colors() {
        let dark = "\
windowBackgroundWhite=-15066598
actionBarDefault=-14013910
windowBackgroundWhiteBlackText=-2039584
windowBackgroundWhiteGrayText=-6250336
divider=-13421773
listSelectorSDK21=-13619152
windowBackgroundWhiteBlueText4=-10967297
";
        let t = parse_attheme("Android Dark", dark).unwrap();
        assert!(t.dark);
        assert_eq!(t.colors, [0x1a1a1a, 0x2a2a2a, 0xe0e0e0, 0xa0a0a0, 0x333333, 0x303030]);
        assert_eq!(t.accent, Some(0x58a6ff));

        let light = "\
windowBackgroundWhite=-657931
actionBarDefault=-11890462
windowBackgroundWhiteBlackText=-15658735
windowBackgroundWhiteGrayText=-11184811
divider=-2236963
listSelectorSDK21=-1513240
windowBackgroundWhiteBlueText4=-14784779
";
        let t = parse_attheme("Android Light", light).unwrap();
        assert!(!t.dark);
        assert_eq!(t.colors, [0xf5f5f5, 0x4a90e2, 0x111111, 0x555555, 0xdddddd, 0xe8e8e8]);
        assert_eq!(t.accent, Some(0x1e66f5));
        assert!(parse_attheme("Empty", "unknown=1").is_err());
    }

    #[test]
    fn light_v1_derives_hover_and_retains_explicit_states_on_export() {
        let source = r#"{
            "schema_version":1,"name":"Cloud","dark":false,
            "canvas":"f7f9fc","surface":"eef2f8","raised":"ffffff","border":"d9e0ea",
            "text":"1e2633","muted":"5e687d","accent":"e5714a","selection":"ffddee","danger":"882244"
        }"#;
        let t = parse_theme(source).unwrap();
        let [bg, _, fg, muted, _, hover] = t.colors;
        assert_ne!(bg, hover);
        for text in [fg, muted] {
            assert!(crate::design::tokens::contrast_ratio(text, hover) >= 4.5);
        }
        assert_eq!(t.states, Some(ThemeStates { raised: 0xffffff, selection: 0xffddee, danger: 0x882244 }));
        let mut colors = t.colors;
        colors[5] = 0xe9eff5;
        let theme = UserTheme {
            name: t.name.clone(),
            dark: t.dark,
            colors,
            accent: t.accent,
            states: t.states,
            design: None,
        };
        let saved = theme_json(&theme);
        let again = parse_theme(&saved).unwrap();
        assert_eq!(again.colors, colors);
        assert_eq!(again.states, t.states);
        assert_eq!(again.accent, t.accent);
    }

    #[test]
    fn theme_schema_v2_parses_validates_and_roundtrips() {
        let source = r##"{
            "design_version": 2,
            "name": "Aurora Fox",
            "author": "ann",
            "mode": "dark",
            "colors": {
                "bg": "#101418", "panel": "#171d24", "fg": "#e8eef5",
                "muted": "#95a3b3", "border": "#2a3340", "hover": "#222b35",
                "accent": "#e5714a"
            },
            "surface": {
                "mode": "blur", "opacity": 0.5, "tint_top": "#112233",
                "tint_bottom": "445566", "rim": 0.2, "solid_files": true,
                "contrast_policy": "protect"
            },
            "layout": {
                "radius": 8.0, "islands_gap": 2.0, "density": "compact",
                "border_style": "crisp", "selection_style": "left_bar",
                "tab_style": "underline"
            },
            "states": { "raised": "#202832", "selection": "#34465c", "danger": "#f08b8b" }
        }"##;
        let theme = parse_theme(source).unwrap();
        assert_eq!(theme.name, "Aurora Fox");
        assert!(theme.dark);
        assert_eq!(theme.colors[0], 0x101418);
        assert_eq!(theme.accent, Some(0xe5714a));
        let design = theme.design.as_ref().unwrap();
        let surface = design.surface.as_ref().unwrap();
        assert_eq!(surface.mode, crate::design::style::SurfaceMode::Blur);
        assert_eq!(surface.opacity, 0.5);
        assert_eq!(surface.tint_top.as_deref(), Some("#112233"));
        assert_eq!(surface.tint_bottom.as_deref(), Some("445566"));
        assert_eq!(surface.contrast_policy, crate::design::style::ContrastPolicy::Protect);
        let layout = design.layout.as_ref().unwrap();
        assert_eq!(layout.radius, 8.0);
        assert_eq!(layout.density, crate::design::style::Density::Compact);
        assert_eq!(layout.selection_style, crate::design::style::SelectionStyle::LeftBar);
        assert_eq!(layout.tab_style, crate::design::style::DesignTabStyle::Underline);
        assert_eq!(theme.states, Some(ThemeStates { raised: 0x202832, selection: 0x34465c, danger: 0xf08b8b }));

        let value = theme_to_json_value(&theme, Some("ann"));
        assert!(value.get("schema_version").is_none(), "v2 must never emit schema_version");
        assert_eq!(value["design_version"], 2);
        assert_eq!(value["name"], "Aurora Fox");
        assert_eq!(value["author"], "ann");
        assert_eq!(value["mode"], "dark");
        assert_eq!(value["colors"]["accent"], "#e5714a");
        assert_eq!(value["surface"]["mode"], "blur");
        assert_eq!(value["layout"]["tab_style"], "underline");
        assert_eq!(value["states"]["raised"], "#202832");
        let reparsed = parse_theme(&value.to_string()).unwrap();
        assert_eq!(reparsed, theme);
    }

    #[test]
    fn theme_schema_v2_rejects_bad_versions_fields_and_names() {
        let base = r##"{"design_version":2,"name":"Ok","mode":"dark","colors":{"bg":"#101010"}}"##;
        assert!(parse_theme(base).is_ok());

        assert!(
            parse_theme(&base.replace("\"design_version\":2", "\"design_version\":3"))
                .unwrap_err()
                .contains("unsupported design_version")
        );
        assert!(parse_theme(r#"{"design_version":2,"name":"Ok","mode":"dark","colors":{},"extra":1}"#).is_err());
        assert!(
            parse_theme(r##"{"design_version":2,"name":"Ok","mode":"dark","colors":{"bg":"#101010","bogus":"#ffffff"}}"##)
                .is_err()
        );
        assert!(
            parse_theme(r##"{"design_version":2,"name":"Ok","mode":"dark","colors":{"bg":"#101010"},"surface":{"mode":"blur","nope":1}}"##)
                .is_err()
        );
        assert!(
            parse_theme(r##"{"design_version":2,"name":"Ok","mode":"dark","colors":{"bg":"#101010"},"surface":{"opacity":1.5}}"##)
                .is_err()
        );
        assert!(parse_theme(r##"{"design_version":2,"name":"Ok","mode":"dark","colors":{"bg":"#101010"},"layout":{"radius":20}}"##).is_err());

        let long_name = "x".repeat(41);
        let long = format!(r##"{{"design_version":2,"name":"{long_name}","mode":"dark","colors":{{"bg":"#101010"}}}}"##);
        assert!(parse_theme(&long).is_err());
        let forty = "x".repeat(40);
        let ok_forty = format!(r##"{{"design_version":2,"name":"{forty}","mode":"dark","colors":{{"bg":"#101010"}}}}"##);
        assert!(parse_theme(&ok_forty).is_ok());
        assert!(
            parse_theme(r##"{"design_version":2,"name":"Bad\u0007Name","mode":"dark","colors":{"bg":"#101010"}}"##)
                .is_err()
        );
        // ThemeFileV1 uses the same 1..=40 character cap.
        let v1_long = format!(
            r##"{{"schema_version":1,"name":"{long_name}","dark":true,"canvas":"101010","surface":"171717","raised":"202020","border":"303030","text":"eeeeee","muted":"999999","accent":"e5714a","selection":"333333","danger":"ff0000"}}"##
        );
        assert!(crate::design::tokens::ThemeFileV1::parse_json(&v1_long).is_err());
    }

    #[test]
    fn install_catalog_json_rejects_accent_mismatch() {
        let json = r##"{"name":"Accent Test","mode":"dark","colors":{"bg":"#101418","panel":"#171d24","fg":"#e8eef5","muted":"#95a3b3","border":"#2a3340","hover":"#222b35","accent":"#e5714a"}}"##;
        let colors = [0x101418, 0x171d24, 0xe8eef5, 0x95a3b3, 0x2a3340, 0x222b35];
        assert!(install_catalog_json(json, "accent-test", true, colors, 0x00ff00).is_err());
        assert!(install_catalog_json(json, "accent-test", false, colors, 0xe5714a).is_err());
        assert!(install_catalog_json(json, "accent-test", true, [0; 6], 0xe5714a).is_err());
    }

    #[test]
    fn migrates_legacy_presets_to_user_themes() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(migrate_legacy_preset_in(dir.path(), "carbon", true), None, "built-in stays built-in");
        assert!(!dir.path().join("migrated-carbon.json").exists());

        let nord = migrate_legacy_preset_in(dir.path(), "nord", true).unwrap();
        assert_eq!(nord, format!("{USER_PREFIX}Nord"));
        let nord_file = dir.path().join("migrated-nord.json");
        let parsed = parse_theme(&std::fs::read_to_string(&nord_file).unwrap()).unwrap();
        assert_eq!(parsed.name, "Nord");
        assert!(parsed.dark);
        assert_eq!(parsed.colors, legacy_preset("nord", true).unwrap().colors);
        assert_eq!(parsed.accent, Some(0x88c0d0));

        let graphite = migrate_legacy_preset_in(dir.path(), "graphite", true).unwrap();
        assert_eq!(graphite, format!("{USER_PREFIX}Графит"));
        let parsed = parse_theme(&std::fs::read_to_string(dir.path().join("migrated-graphite.json")).unwrap()).unwrap();
        assert_eq!(parsed.colors, legacy_preset("graphite", true).unwrap().colors);

        assert_eq!(migrate_legacy_preset_in(dir.path(), "graphite", false), None, "wrong mode");
        assert_eq!(migrate_legacy_preset_in(dir.path(), "does-not-exist", true), None);
    }

    #[test]
    fn migrate_legacy_preset_never_overwrites_existing_file_or_collides_name() {
        let dir = tempfile::tempdir().unwrap();
        let existing_path = dir.path().join("migrated-nord.json");
        let custom_json = r##"{"name":"Nord","mode":"dark","colors":{"bg":"#010203","panel":"#040506","fg":"#fefefe","muted":"#aaaaaa","border":"#333333","hover":"#111111","accent":"#ff0000"}}"##;
        std::fs::write(&existing_path, custom_json).unwrap();

        let key = migrate_legacy_preset_in(dir.path(), "nord", true).unwrap();
        assert_eq!(key, "user:Nord (migrated)");
        assert_eq!(std::fs::read_to_string(&existing_path).unwrap(), custom_json);
        let new_path = dir.path().join("migrated-nord-2.json");
        assert!(new_path.is_file());
        let migrated = parse_theme(&std::fs::read_to_string(&new_path).unwrap()).unwrap();
        assert_eq!(migrated.name, "Nord (migrated)");

        // Running migration again reuses the identical migrated palette.
        let key2 = migrate_legacy_preset_in(dir.path(), "nord", true).unwrap();
        assert_eq!(key2, "user:Nord (migrated)");
        assert!(!dir.path().join("migrated-nord-3.json").exists());
    }

    #[test]
    fn strict_hex_rejects_double_hash_and_plus_sign() {
        assert!(parse_theme(r###"{"name":"Bad","mode":"dark","colors":{"bg":"##112233"}}"###).is_err());
        assert!(parse_theme(r###"{"name":"Bad","mode":"dark","colors":{"bg":"+12345"}}"###).is_err());
    }
}
