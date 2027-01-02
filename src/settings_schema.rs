//! Persistent configuration schemas (`Appearance`, `PreviewSettings`, `UiConfig`, `General`).

use gpui_kit::*;

pub use folderfox_core::ui_config::{UiConfig, format_copy_path};

/// Light/dark/system theme, palettes and colours, in
/// `%APPDATA%\\FolderFox\\appearance.json`:
/// `{"mode":"dark","accent":"8b5cf6","dark_preset":"graphite","colors":{"dark.bg":"101010"},"radius":4}`.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Appearance {
    /// "system", "light" or "dark".
    #[serde(default)]
    pub mode: String,
    /// RGB hex without '#', "system" for the OS accent colour, or None for
    /// the theme's own.
    #[serde(default)]
    pub accent: Option<String>,
    /// Palette (`themes::PRESETS` key) of each mode; None = gpui-kit's own.
    #[serde(default)]
    pub dark_preset: Option<String>,
    #[serde(default)]
    pub light_preset: Option<String>,
    /// Own colours over the palette: "dark.bg" / "light.fg"... -> RGB hex.
    #[serde(default)]
    pub colors: std::collections::BTreeMap<String, String>,
    /// Corner radius in pixels; None = the theme's.
    #[serde(default)]
    pub radius: Option<f32>,
    /// Interface font family; None = the theme's.
    #[serde(default)]
    pub ui_font: Option<String>,
    /// Monospace font family; None = the theme's.
    #[serde(default)]
    pub mono_font: Option<String>,
    /// Window material: glass or metal.
    #[serde(default)]
    pub glass: crate::glass::Glass,
    /// Optional Design System v2 overrides layered over the active theme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<crate::design::style::DesignSpec>,
    /// The user's own look while a preset with a design of its own (WinUI)
    /// is in use; see `carry_look_from`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_aside: Option<SetAsideLook>,
}

/// Settings that would hide the shape of a designed preset.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SetAsideLook {
    pub radius: Option<f32>,
    pub accent: Option<String>,
    pub design: Option<crate::design::style::DesignSpec>,
    /// "dark.*" / "light.*" colours of the modes now on a designed preset.
    pub colors: std::collections::BTreeMap<String, String>,
    /// Dark and light preset each mode had before a designed one; `""` is no
    /// preset, `None` not recorded.
    pub presets: [Option<String>; 2],
}

impl Appearance {
    /// Sets the user's own look aside and brings it back as the preset
    /// selection changes from `before` to `self`. Radius, design and accent are
    /// shared by both modes: they leave when the first mode takes a designed
    /// preset and return when neither has one. Own colours are per mode and
    /// follow their mode. Whatever was changed meanwhile is dropped on return.
    /// Leaving a designed pair in one mode brings back the other mode's earlier
    /// preset as well, so the whole previous look returns at once.
    pub fn carry_look_from(&mut self, before: &Appearance) {
        self.set_aside.clone_from(&before.set_aside);
        let designed = |a: &Appearance| [a.preset_design(true).is_some(), a.preset_design(false).is_some()];
        let was = designed(before);
        if was == [true, true]
            && let Some(own) = &before.set_aside
        {
            let (slot, saved) = match designed(self) {
                [false, true] => (&mut self.light_preset, &own.presets[1]),
                [true, false] => (&mut self.dark_preset, &own.presets[0]),
                // Both or neither changed: the choice stands as made.
                _ => (&mut self.dark_preset, &None),
            };
            if let Some(key) = saved {
                *slot = (!key.is_empty()).then(|| key.clone());
            }
        }
        let is = designed(self);
        let (was_any, is_any) = (was.contains(&true), is.contains(&true));
        if !was_any && is_any {
            self.set_aside = Some(SetAsideLook {
                radius: before.radius,
                accent: before.accent.clone(),
                design: before.design.clone(),
                colors: Default::default(),
                presets: Default::default(),
            });
            self.radius = None;
            self.accent = None;
            self.design = None;
        }
        // Without something set aside there is nothing to move or bring back.
        let Some(own) = &mut self.set_aside else { return };
        for (i, prefix) in ["dark.", "light."].into_iter().enumerate() {
            let of_mode = |k: &String| k.starts_with(prefix);
            if !was[i] && is[i] {
                let preset = if i == 0 { &before.dark_preset } else { &before.light_preset };
                own.presets[i] = Some(preset.clone().unwrap_or_default());
                own.colors.retain(|k, _| !of_mode(k));
                own.colors.extend(before.colors.iter().filter(|(k, _)| of_mode(k)).map(|(k, v)| (k.clone(), v.clone())));
                self.colors.retain(|k, _| !of_mode(k));
            } else if was[i] && !is[i] {
                self.colors.retain(|k, _| !of_mode(k));
                self.colors.extend(own.colors.iter().filter(|(k, _)| of_mode(k)).map(|(k, v)| (k.clone(), v.clone())));
                own.colors.retain(|k, _| !of_mode(k));
            }
        }
        if was_any && !is_any
            && let Some(own) = self.set_aside.take()
        {
            self.radius = own.radius;
            self.accent = own.accent;
            self.design = own.design;
        }
    }

    /// First-run defaults: when the saved file has no valid `dark_preset` key
    /// (or there is no file), dark mode uses the Carbon palette. An explicit
    /// value, including `null`, is a user's choice and is kept, whereas a
    /// rejected invalid field in `recovered` falls back to its default.
    pub fn with_defaults(self, raw: Option<&str>) -> Self {
        let json = raw.and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok());
        self.with_defaults_from_value(json.as_ref(), &[])
    }

    pub fn with_defaults_from_value(
        mut self,
        json: Option<&serde_json::Value>,
        recovered: &[String],
    ) -> Self {
        let kept = |k: &str| {
            json.is_some_and(|v| v.get(k).is_some()) && !recovered.iter().any(|r| r == k)
        };
        if !kept("dark_preset") && self.dark_preset.is_none() {
            self.dark_preset = Some("carbon".into());
        }
        // New profiles follow the OS accent colour; a saved `null` is kept.
        if !kept("accent") && self.accent.is_none() {
            self.accent = Some("system".into());
        }
        self
    }

    pub fn user_theme(&self, dark: bool) -> Option<crate::themes::UserTheme> {
        let name = self.preset_of(dark)?.strip_prefix(crate::themes::USER_PREFIX)?;
        crate::themes::user_theme(name, dark)
    }

    /// The palette key of the mode ("dark" / "light").
    pub fn preset_of(&self, dark: bool) -> Option<&str> {
        if dark { self.dark_preset.as_deref() } else { self.light_preset.as_deref() }
    }

    /// Old layout-only edits stored the default radius even when none was
    /// chosen. The optional appearance radius distinguishes an explicit 6 px
    /// from inheritance and preserves legacy radii across layout edits.
    pub(super) fn radius_override(&self) -> Option<f32> {
        self.design.as_ref()
            .and_then(|d| d.layout.as_ref())
            .map(|layout| layout.radius)
            .filter(|&r| r != crate::design::style::DesignLayout::default().radius)
            .or(self.radius)
    }

    /// The design a built-in preset of the mode brings along, if any.
    pub fn preset_design(&self, dark: bool) -> Option<&'static crate::themes::PresetDesign> {
        self.preset_of(dark)
            .and_then(crate::themes::preset)
            .filter(|p| p.dark == dark)
            .and_then(|p| p.design.as_ref())
    }

    /// Design spec in effect for `dark`: the active user theme's or built-in
    /// preset's design, with any locally saved `Appearance::design`
    /// surface/layout overlay.
    pub fn effective_design(&self, dark: bool) -> crate::design::style::DesignSpec {
        let design = match self.user_theme(dark) {
            Some(theme) => theme.design.unwrap_or_default(),
            None => crate::design::style::DesignSpec {
                surface: None,
                layout: self.preset_design(dark).map(|d| d.layout.clone()),
            },
        };
        self.design_over(design)
    }

    pub(super) fn design_over(
        &self,
        mut design: crate::design::style::DesignSpec,
    ) -> crate::design::style::DesignSpec {
        let own_radius = self.radius_override();
        let radius = own_radius.or_else(|| design.layout.as_ref().map(|l| l.radius));
        if let Some(own) = &self.design {
            if own.surface.is_some() {
                design.surface = own.surface.clone();
            }
            if let Some(own_layout) = &own.layout {
                let inherited = design.layout.as_ref().and_then(|l| l.overlay_radius);
                let mut layout = own_layout.clone();
                layout.overlay_radius = layout.overlay_radius.or(inherited);
                design.layout = Some(layout);
            }
        }
        if let Some(radius) = radius {
            design.layout.get_or_insert_default().radius = radius.clamp(0., crate::design::style::MAX_RADIUS);
        }
        // An own radius also sets the large surfaces: drop the theme's overlay one.
        if own_radius.is_some()
            && let Some(layout) = &mut design.layout
        {
            layout.overlay_radius = self.design.as_ref().and_then(|d| d.layout.as_ref()).and_then(|l| l.overlay_radius);
        }
        design
    }
}

impl Global for Appearance {}

pub const ACCENTS: [(&str, &str); 7] = [
    ("Терракотовый", "e5714a"),
    ("Синий", "3b82f6"),
    ("Фиолетовый", "8b5cf6"),
    ("Розовый", "ec4899"),
    ("Красный", "ef4444"),
    ("Зелёный", "22c55e"),
    ("Бирюзовый", "14b8a6"),
];

fn appearance_file() -> Option<std::path::PathBuf> {
    crate::util::config_dir().map(|d| d.join("appearance.json"))
}

/// Whether `appearance.json` already existed before `init_appearance` wrote
/// defaults (a fresh install saves its appearance before `init_general`).
static APPEARANCE_EXISTED_AT_INIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Set once `init_appearance` captured the pre-init existence above.
static APPEARANCE_INIT_RAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Loads `appearance.json` safely in a single read: missing -> defaults;
/// empty/unparsable -> moved aside as `.corrupt-<ms>` and defaults; other read
/// errors -> marked unreadable so a later save cannot overwrite the user's file
/// with defaults. A valid JSON object with invalid fields recovers all valid
/// fields (including inside nested optional objects) and returns their paths.
fn load_appearance_with_meta(
    path: &std::path::Path,
) -> (Appearance, Option<serde_json::Value>, Vec<String>) {
    let (saved, recovered, raw_json) =
        folderfox_core::config::load_json_field_resilient_with_raw::<Appearance>(path);
    if !recovered.is_empty() {
        eprintln!(
            "appearance.json: recovered from invalid field(s): {}",
            recovered.join(", ")
        );
    }
    let resolved = saved.with_defaults_from_value(raw_json.as_ref(), &recovered);
    (resolved, raw_json, recovered)
}

#[cfg(test)]
fn load_appearance_from(path: &std::path::Path) -> Appearance {
    load_appearance_with_meta(path).0
}

fn migrate_preset_slot(
    slot: &mut Option<String>,
    dark: bool,
    themes_dir: Option<&std::path::Path>,
) -> bool {
    let Some(key) = slot.clone() else {
        return false;
    };
    if key.starts_with(crate::themes::USER_PREFIX) || crate::themes::preset(&key).is_some() {
        return false;
    }
    let migrated = match themes_dir {
        Some(dir) => crate::themes::migrate_legacy_preset_in(dir, &key, dark),
        None => crate::themes::migrate_legacy_preset(&key, dark),
    };
    if let Some(new_key) = migrated {
        *slot = Some(new_key);
        true
    } else {
        false
    }
}

/// One-time upgrades for saved `appearance.json` files:
/// - legacy `glass.on = true` without an explicit `contrast_policy` switches to
///   `Protect` so upgraded glass users keep automatic contrast protection;
/// - removed built-in palette keys become migrated user themes.
/// Returns true when the appearance file should be persisted again.
fn migrate_appearance_in(
    saved: &mut Appearance,
    raw: Option<&serde_json::Value>,
    themes_dir: Option<&std::path::Path>,
) -> bool {
    let mut changed = false;
    if let Some(v) = raw
        && let Some(glass) = v.get("glass")
    {
        let legacy_glass_on = glass.get("on").and_then(|b| b.as_bool()) == Some(true);
        let has_policy = glass
            .as_object()
            .is_some_and(|o| o.contains_key("contrast_policy"));
        if legacy_glass_on && !has_policy {
            saved.glass.contrast_policy = crate::design::style::ContrastPolicy::Protect;
            changed = true;
        }
    }
    if migrate_preset_slot(&mut saved.dark_preset, true, themes_dir) {
        changed = true;
    }
    if migrate_preset_slot(&mut saved.light_preset, false, themes_dir) {
        changed = true;
    }
    changed
}

fn migrate_appearance_v090(saved: &mut Appearance, raw: Option<&serde_json::Value>) -> bool {
    migrate_appearance_in(saved, raw, None)
}

/// Loads and applies the saved appearance; call once at start.
pub fn init_appearance(cx: &mut App) {
    let existed = appearance_file().is_some_and(|f| f.is_file());
    APPEARANCE_EXISTED_AT_INIT.store(existed, std::sync::atomic::Ordering::Relaxed);
    APPEARANCE_INIT_RAN.store(true, std::sync::atomic::Ordering::Relaxed);
    crate::themes::scan_user();
    let (mut saved, raw, recovered) = appearance_file()
        .map(|f| load_appearance_with_meta(&f))
        .unwrap_or_else(|| (Appearance::default().with_defaults(None), None, Vec::new()));
    let migrated = migrate_appearance_v090(&mut saved, raw.as_ref());
    if migrated {
        crate::themes::scan_user();
    }
    // Persist on first run or completed migration, but never clobber a file
    // that needed partial field recovery on startup.
    if recovered.is_empty() && (!existed || migrated) {
        save_appearance(&saved);
    }
    show_appearance(saved, None, cx);
}

pub fn apply_appearance(mut a: Appearance, window: Option<&mut Window>, cx: &mut App) {
    if let Some(before) = cx.try_global::<Appearance>() {
        a.carry_look_from(before);
    }
    save_appearance(&a);
    show_appearance(a, window, cx);
}

pub fn save_appearance(a: &Appearance) {
    if let Some(path) = appearance_file() {
        crate::util::write_json_later(&path, a);
    }
}

/// The system accent in the shade the WinUI preset of the mode uses.
fn system_accent_shade(a: &Appearance, dark: bool) -> Option<u32> {
    let system = crate::sysaccent::system_palette()?;
    let colors = a.preset_of(dark).and_then(crate::themes::preset)?.colors;
    let shade = if dark { system.light2 } else { system.dark1 };
    Some(crate::design::fluent::accent(system.base, shade, dark, &colors[..2]))
}

/// Applies without saving: while a slider is being dragged.
pub fn show_appearance(a: Appearance, window: Option<&mut Window>, cx: &mut App) {
    use gpui_kit::component::{Theme, ThemeMode};
    match a.mode.as_str() {
        "light" => Theme::change(ThemeMode::Light, window, cx),
        "dark" => Theme::change(ThemeMode::Dark, window, cx),
        _ => Theme::sync_system_appearance(window, cx),
    }
    let stock = Theme::global(cx).colors;
    let dark = Theme::global(cx).mode.is_dark();
    // WinUI presets follow the system accent unless the user picked a colour.
    let fluent_accent = a
        .preset_design(dark)
        .filter(|_| matches!(a.accent.as_deref(), None | Some("system")))
        .and_then(|_| system_accent_shade(&a, dark));
    let accent_rgb = fluent_accent.or_else(|| match a.accent.as_deref() {
        Some("system") => crate::sysaccent::system_accent(),
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => None,
    });
    let theme = Theme::global_mut(cx);
    crate::design::theme_bridge::apply_palette(theme, &a, accent_rgb);
    let design_spec = a.effective_design(dark);
    let _resolved = crate::design::resolve::ResolvedDesign::apply(&a, dark, cx);
    // A WinUI preset brings Mica where Windows has it, unless a material of the
    // user's own is on.
    let mica = (_resolved.fluent && !a.glass.on && design_spec.surface.is_none())
        .then(|| crate::glass::winui_surface(dark, cx))
        .flatten();
    crate::glass::apply_surface(&a.glass, design_spec.surface.as_ref().or(mica.as_ref()), cx);
    let (a_ui_font, a_mono_font) = (a.ui_font.clone(), a.mono_font.clone());
    let fluent_before = crate::ui::fluent();
    crate::ui::set_fluent(_resolved.fluent);
    cx.set_global(a);
    // The interface icons follow the preset.
    if fluent_before != _resolved.fluent {
        let g = General::get(cx);
        crate::ui_icons::apply(&g.icon_pack, &g.ui_icon_pack, false, cx);
    }
    // Theme::change resets font sizes; keep the UI scale.
    let scale = crate::pane::ui_scale(cx);
    let theme = Theme::global_mut(cx);
    theme.font_size = px(16. * scale);
    theme.mono_font_size = px(13. * scale);
    // Fonts: remember the theme's own on the first call, restore them for None.
    static THEME_FONTS: std::sync::OnceLock<(SharedString, SharedString)> = std::sync::OnceLock::new();
    let (def_ui, def_mono) = THEME_FONTS.get_or_init(|| (theme.font_family.clone(), theme.mono_font_family.clone()));
    let pick = |own: &Option<String>, def: &SharedString| match own.as_deref().map(str::trim) {
        Some(f) if !f.is_empty() => SharedString::from(f.to_string()),
        _ => def.clone(),
    };
    let (ui, mono) = (pick(&a_ui_font, def_ui), pick(&a_mono_font, def_mono));
    theme.font_family = ui;
    theme.mono_font_family = mono;
    // Dialogs dim the window behind them clearly (the default is ~5%).
    theme.overlay = gpui_kit::hsla(0., 0., 0., if theme.mode.is_dark() { 0.5 } else { 0.32 });
    // WinUI: its smoke layer and control animation times and curves; the
    // library's own are remembered on the first call.
    thread_local!(static THEME_MOTION: std::cell::OnceCell<gpui_kit::component::theme::MotionTokens> = const { std::cell::OnceCell::new() });
    theme.motion = THEME_MOTION.with(|stock| stock.get_or_init(|| theme.motion.clone()).clone());
    if _resolved.fluent {
        use crate::design::fluent::{FAST_MS, FASTER_MS, NORMAL_MS, SMOKE_ALPHA};
        use gpui_kit::base::motion::Easing;
        theme.overlay.a = SMOKE_ALPHA;
        let motion = &mut theme.motion;
        motion.duration_fast = std::time::Duration::from_millis(FASTER_MS);
        motion.duration_normal = std::time::Duration::from_millis(FAST_MS);
        motion.duration_slow = std::time::Duration::from_millis(NORMAL_MS);
        for (curve, [x1, y1, x2, y2]) in [
            (&mut motion.easing_enter, [0., 0., 0., 1.]),
            (&mut motion.easing_move, [0., 0., 0., 1.]),
            (&mut motion.easing_exit, [1., 0., 1., 1.]),
        ] {
            if let Ok(fluent) = Easing::cubic_bezier(x1, y1, x2, y2) {
                *curve = fluent;
            }
        }
    }
    // The library paints buttons, check boxes and dialogs from a second copy of
    // the colours, which only `Theme::update` brings in line: hand it every
    // edit above as one.
    let colors = theme.colors;
    theme.colors = stock;
    Theme::update(cx, |t| t.colors = colors);
    cx.refresh_windows();
}

/// What the preview pane shows, in `%APPDATA%\\FolderFox\\preview.json`:
/// `{"off":["exe"],"office_system":true,"max_mb":300}`. Kinds are the keys of
/// `preview::KINDS`; storing the switched-off ones keeps new kinds on.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PreviewSettings {
    pub off: std::collections::BTreeSet<String>,
    /// Windows: Office and other documents through Explorer's preview
    /// handlers when one is installed (otherwise FolderFox's own text view).
    pub office_system: bool,
    /// Heavy formats (3D, STEP, PSD, PDF, RAW, archives) above this size are skipped;
    /// 0 = no limit.
    pub max_mb: u64,
    /// Hints under pictures, models and archives ("wheel to zoom"...).
    pub hints: bool,
    /// Format details: pages, tags, picture size...
    pub props: bool,
    /// Name, type, size and date of the file under the preview.
    pub details: bool,
    /// Files inside archives are unpacked to a temporary folder and shown
    /// like any other file.
    pub archive_files: bool,
    /// Videos play in the preview through libmpv (when installed).
    pub player: bool,
    /// Quick look (Space): videos and music start by themselves.
    pub look_autoplay: bool,
    /// Quick look: the window takes the size of what it shows.
    pub look_fit: bool,
}

impl Default for PreviewSettings {
    fn default() -> Self {
        Self {
            off: Default::default(),
            office_system: true,
            max_mb: 300,
            hints: true,
            props: true,
            details: true,
            archive_files: true,
            player: true,
            look_autoplay: true,
            look_fit: true,
        }
    }
}

impl Global for PreviewSettings {}

impl PreviewSettings {
    pub fn get(cx: &App) -> PreviewSettings {
        cx.try_global::<PreviewSettings>().cloned().unwrap_or_default()
    }

    pub fn on(&self, kind: &str) -> bool {
        !self.off.contains(kind)
    }
}

fn preview_file() -> Option<std::path::PathBuf> {
    crate::util::config_dir().map(|d| d.join("preview.json"))
}

/// Loads `preview.json` safely: missing -> defaults; empty/unparsable ->
/// moved aside as `.corrupt-<ms>` and defaults; other read errors -> marked
/// unreadable so a later save cannot overwrite the user's file with defaults.
fn load_preview_settings_from(path: &std::path::Path) -> PreviewSettings {
    use folderfox_core::config;
    let text = match config::read_config_retry(path) {
        Ok(text) => {
            config::clear_unreadable(path);
            text
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return PreviewSettings::default(),
        Err(_) => {
            config::mark_unreadable(path);
            return PreviewSettings::default();
        }
    };
    if text.trim().is_empty() {
        if config::backup_corrupt(path).is_none() && path.is_file() {
            config::mark_unreadable(path);
        }
        return PreviewSettings::default();
    }
    match serde_json::from_str::<PreviewSettings>(&text) {
        Ok(settings) => settings,
        Err(_) => {
            if config::backup_corrupt(path).is_none() && path.is_file() {
                config::mark_unreadable(path);
            }
            PreviewSettings::default()
        }
    }
}

pub fn init_preview_settings(cx: &mut App) {
    let saved = preview_file().map(|f| load_preview_settings_from(&f)).unwrap_or_default();
    cx.set_global(saved);
}

/// Saves and applies; the preview pane reloads what it shows.
pub fn set_preview_settings(s: PreviewSettings, cx: &mut App) {
    if let Some(path) = preview_file() {
        crate::util::write_json_later(&path, &s);
    }
    cx.set_global(s);
}

fn default_true() -> bool {
    true
}

/// Controls where folders appear relative to files when sorting a listing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderSortMode {
    /// Folders always stay above files (Explorer behavior).
    #[default]
    AlwaysFirst,
    /// Folders stay above files only when sorting by name.
    FirstByNameOnly,
    /// Folders and files are mixed together according to the sort column.
    Mixed,
}

impl FolderSortMode {
    pub const ALL: [FolderSortMode; 3] = [
        FolderSortMode::AlwaysFirst,
        FolderSortMode::FirstByNameOnly,
        FolderSortMode::Mixed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FolderSortMode::AlwaysFirst => "Всегда сверху",
            FolderSortMode::FirstByNameOnly => "Только по имени",
            FolderSortMode::Mixed => "Вперемешку",
        }
    }
}

/// General options, in `%APPDATA%\\FolderFox\\general.json`:
/// `{"search":"auto","language":"ru"}`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct General {
    /// "auto" (index, else fzf, else folder walk), "index", "fzf" or "builtin".
    pub search: String,
    /// "ru" or "en".
    pub language: String,
    /// Filter and search fields stay open in the toolbar instead of folding
    /// into icons when empty.
    pub fields_open: bool,
    /// Show " → target" after symlink names in the file list.
    pub show_link_targets: bool,
    /// Hidden files (dot files, Windows hidden attribute) in every pane; Ctrl+H flips it.
    pub show_hidden: bool,
    /// A synthetic ".." row at the top of the file list opens the parent folder.
    #[serde(default)]
    pub show_parent_row: bool,
    /// Show selection checkboxes in Details view (with Select All in header).
    #[serde(default)]
    pub selection_checkboxes: bool,
    /// Where folders appear relative to files when sorting.
    #[serde(default)]
    pub folder_sort: FolderSortMode,
    /// Replace Windows-invalid characters when confirming a single rename.
    #[serde(default = "default_true")]
    pub sanitize_rename: bool,
    /// Copy path format: "raw" (as-is), "quoted" ("..."), or "forward_slash" (with `/`).
    #[serde(default)]
    pub copy_path_format: String,
    /// Show every file size in the Size column in KB (like Windows File Explorer).
    #[serde(default)]
    pub size_in_kb: bool,
    /// Terminal command for "open terminal here" (empty = automatic).
    pub terminal: String,
    /// Folders handed over by other programs: "tab" (a new tab of the open
    /// window) or "window" (a new window).
    pub folder_target: String,
    /// Show the FPS / frame time / memory badge in the status bar (also in release builds).
    pub show_perf: bool,
    /// Keep running quietly in the system tray (Windows) with trimmed RAM when windows close.
    pub keep_in_tray: bool,
    /// Intercept newly opened Windows Explorer windows (`CabinetWClass`) and redirect to FolderFox.
    pub catch_explorer: bool,
    /// Icon pack: "" = platform default, "builtin", "system", "theme:<id>" (freedesktop) or a legacy folder pack name.
    pub icon_pack: String,
    /// Empty follows the file pack. "builtin" keeps stock UI icons.
    pub ui_icon_pack: String,
    /// Use FolderFox's own fast context menu on Windows (with "Windows system menu..." & Shift+RMB fallback).
    pub own_context_menu: bool,
    /// Get the programs of a file type while the pointer rests on a file.
    pub menu_ahead: bool,
    /// Move local-drive files straight into `$Recycle.Bin` instead of waiting for Shell COM.
    pub fast_recycle: bool,
    /// Serialize concurrent copy/move jobs targeting the same physical disk.
    pub disk_queue_enabled: bool,
    /// Maximum concurrent copy/move jobs per physical disk when `disk_queue_enabled` is on.
    pub disk_queue_max_per_disk: usize,
    /// Periodically check for signed releases in the background (skips metered connections & active copies).
    pub auto_update: bool,
    /// Show the "What's new" dialog once after upgrading to a new version.
    #[serde(default = "default_true")]
    pub show_whats_new: bool,
    /// Last app version seen on startup (empty on a fresh install).
    #[serde(default)]
    pub last_seen_version: String,
    /// Whether the first-run default file manager prompt has already been handled.
    #[serde(default)]
    pub first_run_prompted: bool,
    /// In-memory only: the profile already had config files before this launch
    /// (used by startup onboarding; never written to `general.json`).
    #[serde(skip)]
    pub had_existing_config: bool,
    /// Optional mirror / proxy base URL for release checks (empty = GitHub Releases directly).
    pub update_mirror: String,
    /// Linux: also put `text/uri-list` on the clipboard when copying files
    /// (on by default, as Thunar does): apps that take files (messengers,
    /// browser uploads, Qt and Electron apps) paste the file, text fields
    /// still get the plain path. Off only for an app that pastes file://.
    pub clipboard_files: bool,
    /// Right-button mouse gestures in file panes (see `gesture.rs`).
    pub mouse_gestures: bool,
    /// Scrollbar over the right edge of the file list.
    pub list_scrollbar: bool,
    /// Middle-button autoscroll in the file list.
    pub middle_autoscroll: bool,
    /// Fine (continuous) view zoom; off = the old whole levels.
    pub smooth_zoom: bool,
    /// Animations: "system" (as the system says), "on" or "off".
    pub motion: String,
    /// Keep the last operations and errors in memory, and crashes in a file,
    /// for a problem report the user makes by hand.
    pub keep_log: bool,
    /// Context menu rows moved ("more") or hidden ("hidden") by id, see `menu::ROWS`.
    pub menu_rows: std::collections::BTreeMap<String, String>,
    /// Command of the code editor offered in the context menu (empty = none);
    /// "{path}" is replaced by the files, else they are appended.
    pub editor: String,
    /// What "Create archive" offers and what happens after unpacking.
    pub archives: crate::archive_dialog::ArchivePrefs,
    pub plugins: crate::plugins::Prefs,
    /// The mouse wheel scrolls lists smoothly instead of in steps.
    pub smooth_scroll: bool,
    /// Custom UI chrome & feature visibility settings.
    pub ui: UiConfig,
    /// "Convert to" options (ffmpeg).
    pub convert: crate::convert::ConvertConfig,
    /// Folder sizes in the list, like those of files (local drives).
    pub folder_sizes: bool,
    /// Columns of the Details view (widths, order).
    pub columns: crate::columns::Columns,
    /// File name extensions in the list.
    pub show_extensions: bool,
    /// A long name is cut in the middle ("План…ездки.md"), keeping its end
    /// and extension in sight; off: cut at the end.
    pub cut_names_in_middle: bool,
    /// Over an empty list, why it is empty and a button for what to do
    /// (create a folder, reset the filter, show hidden files, retry).
    pub empty_hints: bool,
    /// Protected system files (desktop.ini) together with the hidden ones (Windows).
    pub show_system: bool,
    /// Folder names as Windows shows them, from desktop.ini.
    pub localized_names: bool,
    /// Folders of pictures and videos open as a grid.
    pub adaptive_view: bool,
    /// The preview opens by itself on an ultrawide window.
    pub wide_preview: bool,
    /// A second pane opens by itself on an ultrawide window.
    pub wide_dual: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            search: "auto".into(),
            // First start: the system language (Russian or English).
            language: crate::i18n::system_language().into(),
            fields_open: false,
            show_link_targets: false,
            show_hidden: false,
            show_parent_row: false,
            selection_checkboxes: false,
            folder_sort: FolderSortMode::AlwaysFirst,
            sanitize_rename: default_true(),
            copy_path_format: "raw".into(),
            size_in_kb: false,
            terminal: String::new(),
            folder_target: "tab".into(),
            show_perf: cfg!(feature = "dev"),
            keep_in_tray: false,
            catch_explorer: false,
            icon_pack: String::new(),
            ui_icon_pack: String::new(),
            own_context_menu: true,
            menu_ahead: true,
            fast_recycle: true,
            disk_queue_enabled: true,
            disk_queue_max_per_disk: 1,
            auto_update: true,
            show_whats_new: true,
            last_seen_version: String::new(),
            first_run_prompted: false,
            had_existing_config: false,
            update_mirror: String::new(),
            clipboard_files: true,
            mouse_gestures: true,
            list_scrollbar: true,
            middle_autoscroll: true,
            smooth_zoom: true,
            motion: "system".into(),
            smooth_scroll: true,
            menu_rows: Default::default(),
            editor: String::new(),
            archives: Default::default(),
            plugins: Default::default(),
            keep_log: true,
            ui: UiConfig::default(),
            convert: Default::default(),
            folder_sizes: true,
            columns: Default::default(),
            show_extensions: true,
            cut_names_in_middle: true,
            empty_hints: true,
            show_system: false,
            localized_names: true,
            adaptive_view: false,
            wide_preview: true,
            wide_dual: false,
        }
    }
}

impl Global for General {}

impl General {
    pub fn get(cx: &App) -> General {
        cx.try_global::<General>().cloned().unwrap_or_default()
    }

    pub fn search_engine(&self) -> crate::everything::Engine {
        use crate::everything::Engine;
        match self.search.as_str() {
            "index" => Engine::Index,
            "builtin" => Engine::Builtin,
            "fzf" => Engine::Fzf,
            "folderfox" => Engine::FolderFox,
            _ => Engine::Auto,
        }
    }
    pub fn format_copy_path(&self, path: &std::path::Path) -> String {
        format_copy_path(path, &self.copy_path_format)
    }
}

fn general_file() -> Option<std::path::PathBuf> {
    crate::util::config_dir().map(|d| d.join("general.json"))
}

/// Whether a profile without `general.json` still belongs to an existing user
/// (an older `session.json` and/or `appearance.json` was already on disk).
fn profile_had_existing_config(general_exists: bool, session_exists: bool, appearance_existed: bool) -> bool {
    general_exists || session_exists || appearance_existed
}

fn migrate_general(saved: &mut General, existed: bool) -> bool {
    let mut persist = false;
    // A general.json already on disk belongs to an existing user: never nag
    // them with the first-run default file manager opt-in on upgrade.
    if existed && !saved.first_run_prompted {
        saved.first_run_prompted = true;
        persist = true;
    }
    if saved.ui.layout_version < 4 {
        // Legacy v0.7.2 used `downloads_tab = false` to also disable recording
        // download history; preserve that opt-out on upgrade.
        if !saved.ui.downloads_tab {
            saved.ui.record_downloads = false;
        }
        if saved.ui.layout_version == 2 {
            // One-time migration from dev.16 layouts: show the tool dock again.
            saved.ui.show_sidebar_tools = true;
            persist = true;
        }
        saved.ui.layout_version = 4;
    }
    persist
}

pub fn init_general(cx: &mut App) {
    let existed = general_file().is_some_and(|f| f.is_file());
    let dir = crate::util::config_dir();
    let session_exists = dir.as_deref().is_some_and(|d| d.join("session.json").is_file());
    let appearance_existed = if APPEARANCE_INIT_RAN.load(std::sync::atomic::Ordering::Relaxed) {
        APPEARANCE_EXISTED_AT_INIT.load(std::sync::atomic::Ordering::Relaxed)
    } else {
        dir.as_deref().is_some_and(|d| d.join("appearance.json").is_file())
    };
    let had_existing_config = profile_had_existing_config(existed, session_exists, appearance_existed);
    let mut saved: General = general_file()
        .map(|f| {
            let (value, recovered) = folderfox_core::config::load_json_field_resilient::<General>(&f);
            if !recovered.is_empty() {
                eprintln!(
                    "general.json: recovered from invalid field(s): {}",
                    recovered.join(", ")
                );
            }
            value
        })
        .unwrap_or_default();
    saved.had_existing_config = had_existing_config;
    if migrate_general(&mut saved, had_existing_config) {
        if let Some(path) = general_file() {
            let _ = crate::util::write_json_atomic(&path, &saved, false);
        }
    }
    crate::download_list::switch(saved.ui.record_downloads);
    crate::fs::LOCALIZED_NAMES.store(saved.localized_names, std::sync::atomic::Ordering::Relaxed);
    crate::fs::SIZE_IN_KB.store(saved.size_in_kb, std::sync::atomic::Ordering::Relaxed);
    crate::gesture::set_enabled(saved.mouse_gestures);
    crate::motion::set_smooth_scroll(saved.smooth_scroll);
    crate::report::set_enabled(saved.keep_log);
    crate::motion::apply(&saved.motion, cx);
    crate::folder_sizes::set_enabled(saved.folder_sizes);
    crate::i18n::set_language(&saved.language);
    crate::pane::configure_list_features(saved.smooth_zoom, saved.list_scrollbar, saved.middle_autoscroll);
    crate::icon_theme::set_active(&saved.icon_pack);
    crate::ui_icons::apply(&saved.icon_pack, &saved.ui_icon_pack, false, cx);
    crate::ops::configure_queue(
        saved.fast_recycle,
        saved.disk_queue_enabled,
        saved.disk_queue_max_per_disk,
    );
    #[cfg(target_os = "linux")]
    crate::clipboard_serve::set_offer_uri_list(saved.clipboard_files);
    #[cfg(windows)]
    apply_explorer_catch(saved.catch_explorer);
    cx.set_global(saved);
}

#[cfg(windows)]
fn apply_explorer_catch(on: bool) {
    folderfox_win::explorer_catch::set_enabled(on, |caught| {
        if let Ok(exe) = std::env::current_exe() {
            let mut cmd = std::process::Command::new(exe);
            if let Some(sel) = caught.selected {
                cmd.arg(sel);
            } else {
                cmd.arg(caught.folder);
            }
            let _ = cmd.spawn();
        }
    });
}

static SAVE_ERROR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Write `general.json` on a background worker, coalescing rapid changes
/// (typing in the terminal/editor fields) into one debounced write.
const GENERAL_SAVE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(150);

struct PendingGeneralSave {
    path: std::path::PathBuf,
    value: General,
    due: std::time::Instant,
    generation: u64,
}

static PENDING_GENERAL_SAVE: std::sync::Mutex<Option<PendingGeneralSave>> = std::sync::Mutex::new(None);
static PENDING_GENERAL_WAKE: std::sync::Condvar = std::sync::Condvar::new();
static GENERAL_WRITER_STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
static GENERAL_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static GENERAL_SAVE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn start_general_writer() {
    let _ = GENERAL_WRITER_STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("general-save".into())
            .spawn(general_writer_loop);
    });
}

/// Writes `value` only if no newer save has been scheduled since `generation`.
/// The caller must hold `GENERAL_WRITE_LOCK` so an older background job can
/// never overwrite a newer value or clobber `SAVE_ERROR`.
fn write_general_generation_locked(
    path: &std::path::Path,
    value: &General,
    generation: u64,
    _write_guard: &std::sync::MutexGuard<'_, ()>,
) {
    if generation < GENERAL_SAVE_GENERATION.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let saved = crate::util::write_json_atomic(path, value, false);
    *SAVE_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = saved.err().map(|e| e.to_string());
}

#[cfg(test)]
fn write_general_generation(path: &std::path::Path, value: &General, generation: u64) {
    let guard = GENERAL_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    write_general_generation_locked(path, value, generation, &guard);
}

fn general_writer_loop() {
    loop {
        {
            let mut pending = PENDING_GENERAL_SAVE.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let Some(due) = pending.as_ref().map(|p| p.due) else {
                    pending = PENDING_GENERAL_WAKE.wait(pending).unwrap_or_else(|e| e.into_inner());
                    continue;
                };
                let now = std::time::Instant::now();
                if now >= due {
                    break;
                }
                let (guard, _) = PENDING_GENERAL_WAKE
                    .wait_timeout(pending, due - now)
                    .unwrap_or_else(|e| e.into_inner());
                pending = guard;
            }
        }
        // Acquire the write lock BEFORE taking `pending` so `flush_general_save`
        // can never observe an empty queue while this write is still in flight.
        let write_guard = GENERAL_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let job = {
            let mut pending = PENDING_GENERAL_SAVE.lock().unwrap_or_else(|e| e.into_inner());
            if pending.as_ref().is_some_and(|p| std::time::Instant::now() >= p.due) {
                pending.take()
            } else {
                None
            }
        };
        if let Some(job) = job {
            write_general_generation_locked(&job.path, &job.value, job.generation, &write_guard);
        }
    }
}

fn schedule_general_save(path: std::path::PathBuf, value: General) -> u64 {
    start_general_writer();
    let mut pending = PENDING_GENERAL_SAVE.lock().unwrap_or_else(|e| e.into_inner());
    let generation = GENERAL_SAVE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    *pending = Some(PendingGeneralSave {
        path,
        value,
        due: std::time::Instant::now() + GENERAL_SAVE_DEBOUNCE,
        generation,
    });
    PENDING_GENERAL_WAKE.notify_one();
    generation
}

/// Flushes any pending debounced `general.json` save immediately (called on app quit),
/// and waits for any already in-flight background write to finish. The other
/// queued config files (tags, keymap, appearance) are written too.
pub fn flush_general_save() {
    crate::util::flush_queued_writes();
    let write_guard = GENERAL_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let job = {
        let mut pending = PENDING_GENERAL_SAVE.lock().unwrap_or_else(|e| e.into_inner());
        pending.take()
    };
    if let Some(job) = job {
        write_general_generation_locked(&job.path, &job.value, job.generation, &write_guard);
    }
}

/// Why the last change of the settings is not on the disk.
pub fn save_error() -> Option<String> {
    SAVE_ERROR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn set_general(g: General, cx: &mut App) {
    crate::fs::LOCALIZED_NAMES.store(g.localized_names, std::sync::atomic::Ordering::Relaxed);
    crate::fs::SIZE_IN_KB.store(g.size_in_kb, std::sync::atomic::Ordering::Relaxed);
    crate::gesture::set_enabled(g.mouse_gestures);
    crate::motion::set_smooth_scroll(g.smooth_scroll);
    crate::report::set_enabled(g.keep_log);
    crate::download_list::switch(g.ui.record_downloads);
    crate::plugins::apply(&g);
    crate::cloud_vfs::set_plugin_prefs(g.plugins.clone());
    crate::motion::apply(&g.motion, cx);
    crate::folder_sizes::set_enabled(g.folder_sizes);
    crate::i18n::set_language(&g.language);
    crate::cloud_vfs::invalidate_accounts();
    crate::pane::configure_list_features(g.smooth_zoom, g.list_scrollbar, g.middle_autoscroll);
    crate::icon_theme::set_active(&g.icon_pack);
    crate::ui_icons::apply(&g.icon_pack, &g.ui_icon_pack, false, cx);
    crate::ops::configure_queue(
        g.fast_recycle,
        g.disk_queue_enabled,
        g.disk_queue_max_per_disk,
    );
    #[cfg(target_os = "linux")]
    crate::clipboard_serve::set_offer_uri_list(g.clipboard_files);
    #[cfg(windows)]
    apply_explorer_catch(g.catch_explorer);
    if let Some(path) = general_file() {
        schedule_general_save(path, g.clone());
    }
    cx.set_global(g);
    cx.refresh_windows();
}

#[cfg(test)]
#[path = "settings_schema_tests.rs"]
mod tests;

// Ignored benchmarks, see docs/DEVELOPING.md.
#[cfg(test)]
#[path = "settings_bench.rs"]
mod bench;
