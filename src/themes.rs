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
}

pub const PRESETS: &[Preset] = &[
    Preset { key: "carbon", name: "Карбон", dark: true, colors: crate::design::tokens::DesignTokens::CARBON.legacy_six() },
    Preset { key: "slate", name: "Сланцевая", dark: true, colors: [0x16181d, 0x1e2128, 0xe6e9ef, 0x8e95a5, 0x2c313c, 0x282d37] },
    Preset { key: "graphite", name: "Графит", dark: true, colors: [0x1e1f22, 0x2b2d30, 0xdfe1e5, 0x9ea1a6, 0x393b40, 0x35373b] },
    Preset { key: "midnight", name: "Полночь", dark: true, colors: [0x101622, 0x172030, 0xe4e9f2, 0x93a1b7, 0x263248, 0x1e293d] },
    Preset { key: "oled", name: "Чёрная", dark: true, colors: [0x000000, 0x0a0a0a, 0xe5e5e5, 0x8a8a8a, 0x1f1f1f, 0x1a1a1a] },
    Preset { key: "forest", name: "Лес", dark: true, colors: [0x15201b, 0x1b2a23, 0xdce8e0, 0x8aa396, 0x2a3d33, 0x24362d] },
    Preset { key: "coffee", name: "Кофе", dark: true, colors: [0x211b17, 0x2b231e, 0xece3da, 0xa3958a, 0x3d322b, 0x372d26] },
    Preset { key: "plum", name: "Слива", dark: true, colors: [0x1d1724, 0x261e30, 0xe9e1f2, 0x9d90ad, 0x382c46, 0x31263e] },
    Preset { key: "paper", name: "Бумага", dark: false, colors: [0xfbf7ef, 0xf2ecdf, 0x2b2620, 0x6d6255, 0xe0d7c5, 0xe9e1d1] },
    Preset { key: "frost", name: "Иней", dark: false, colors: [0xf7f9fc, 0xeef2f8, 0x1e2633, 0x5e687d, 0xd9e0ea, 0xe3e9f2] },
    Preset { key: "mint", name: "Мята", dark: false, colors: [0xf5fbf8, 0xe9f5ef, 0x1d2a24, 0x546f62, 0xd3e6dc, 0xdeefe6] },
    Preset { key: "contrast", name: "Контрастная", dark: false, colors: [0xffffff, 0xf0f0f0, 0x000000, 0x3a3a3a, 0x8a8a8a, 0xdcdcdc] },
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
    let hex = text.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return Err(format!("bad color {text:?}"));
    }
    u32::from_str_radix(hex, 16).map_err(|_| format!("bad color {text:?}"))
}

/// Parses a theme file; Err is a short reason for the settings page.
pub fn parse_theme(text: &str) -> Result<UserTheme, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if v.get("schema_version").is_some() {
        let (name, tokens) = crate::design::tokens::ThemeFileV1::parse_json(text)?;
        return Ok(UserTheme {
            name,
            dark: tokens.dark,
            colors: tokens.legacy_six(),
            accent: Some(tokens.accent),
            states: Some(ThemeStates { raised: tokens.raised, selection: tokens.selection, danger: tokens.danger }),
        });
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
    Ok(UserTheme { name, dark, colors, accent, states: None })
}

/// Reads the themes folder into the list `user_themes` returns; the result is
/// one short line per invalid file.
pub fn scan_user() -> Vec<String> {
    let (mut found, mut errors) = (Vec::<UserTheme>::new(), Vec::new());
    if let Some(entries) = user_dir().and_then(|d| std::fs::read_dir(d).ok()) {
        for e in entries.flatten().take(200) {
            let path = e.path();
            if path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let fname = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let text = match std::fs::metadata(&path) {
                Ok(m) if !m.is_file() => Err("not a file".to_string()),
                Ok(m) if m.len() > 64 * 1024 => Err("file too large".to_string()),
                Ok(_) => {
                    use std::io::Read;
                    let mut t = String::new();
                    std::fs::File::open(&path)
                        .and_then(|f| f.take(64 * 1024 + 1).read_to_string(&mut t))
                        .map_err(|e| e.to_string())
                        .and_then(|_| if t.len() > 64 * 1024 { Err("file too large".to_string()) } else { Ok(t) })
                }
                Err(e) => Err(e.to_string()),
            };
            match text.and_then(|t| parse_theme(&t)) {
                Ok(t) if found.iter().any(|f| f.name == t.name && f.dark == t.dark) => {
                    errors.push(format!("{fname}: duplicate name"))
                }
                Ok(t) => found.push(t),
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

/// The JSON of a theme file.
fn theme_json(name: &str, dark: bool, colors: [u32; 6], accent: u32, states: Option<ThemeStates>) -> String {
    if let Some(states) = states {
        let hex = |rgb| format!("#{rgb:06x}");
        let [bg, panel, fg, muted, border, hover] = colors;
        let file = crate::design::tokens::ThemeFileV1 {
            schema_version: crate::design::tokens::THEME_SCHEMA_VERSION,
            name: name.into(),
            dark,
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
        return serde_json::to_string_pretty(&file).unwrap_or_default();
    }
    let mut map = serde_json::Map::new();
    for (i, (role, _)) in ROLES.iter().enumerate() {
        map.insert(role.to_string(), format!("#{:06x}", colors[i]).into());
    }
    map.insert("accent".into(), format!("#{accent:06x}").into());
    let v = serde_json::json!({ "name": name, "mode": if dark { "dark" } else { "light" }, "colors": map });
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

/// Writes the theme to `themes/<name>.json`; returns the file.
pub fn export(name: &str, dark: bool, colors: [u32; 6], accent: u32, states: Option<ThemeStates>) -> Result<std::path::PathBuf, String> {
    if states.is_some() && (name.trim().is_empty() || name.trim().len() > 64) {
        return Err("theme name must be 1..=64 characters".into());
    }
    let dir = user_dir().ok_or("no config dir")?;
    let path = dir.join(format!("{}.json", file_stem(name)));
    let json = theme_json(name, dark, colors, accent, states);
    crate::util::write_bytes_atomic(&path, json.as_bytes(), false).map_err(|e| e.to_string())?;
    Ok(path)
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

    #[test]
    fn hex_roundtrip() {
        for p in PRESETS {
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
        for p in PRESETS {
            let [bg, panel, _, muted, _, hover] = p.colors;
            for (surface, what) in [(bg, "background"), (panel, "panel"), (hover, "hover")] {
                let r = crate::design::tokens::contrast_ratio(muted, surface);
                assert!(r >= 4.5, "{}: muted on {what} is {r:.2}", p.key);
            }
        }
    }

    #[test]
    fn preset_keys_are_unique() {
        let mut keys: Vec<_> = PRESETS.iter().map(|p| p.key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), PRESETS.len());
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
        let t = parse_theme(&theme_json("My", true, colors, 0x112233, None)).unwrap();
        assert_eq!((t.colors, t.accent, t.name.as_str()), (colors, Some(0x112233), "My"));
        assert_eq!(file_stem("a/b:c"), "a_b_c");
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
        let saved = theme_json(&t.name, t.dark, colors, t.accent.unwrap(), t.states);
        let again = parse_theme(&saved).unwrap();
        assert_eq!(again.colors, colors);
        assert_eq!(again.states, t.states);
        assert_eq!(again.accent, t.accent);
    }
}
