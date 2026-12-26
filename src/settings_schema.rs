//! Persistent configuration schemas (`Appearance`, `PreviewSettings`, `UiConfig`, `General`).

use gpui_kit::*;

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
}

impl Appearance {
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

    /// Design spec in effect for `dark`: the active user theme's design,
    /// with any locally saved `Appearance::design` surface/layout overlay.
    pub fn effective_design(&self, dark: bool) -> crate::design::style::DesignSpec {
        let mut design = self
            .user_theme(dark)
            .and_then(|theme| theme.design)
            .unwrap_or_default();
        if let Some(own) = &self.design {
            if own.surface.is_some() {
                design.surface = own.surface.clone();
            }
            if own.layout.is_some() {
                design.layout = own.layout.clone();
            }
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

pub fn apply_appearance(a: Appearance, window: Option<&mut Window>, cx: &mut App) {
    save_appearance(&a);
    show_appearance(a, window, cx);
}

pub fn save_appearance(a: &Appearance) {
    if let Some(path) = appearance_file() {
        let _ = crate::util::write_json_atomic(&path, a, false);
    }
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
    let accent_rgb = match a.accent.as_deref() {
        Some("system") => crate::sysaccent::system_accent(),
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => None,
    };
    let theme = Theme::global_mut(cx);
    crate::design::theme_bridge::apply_palette(theme, &a, accent_rgb);
    let dark = Theme::global(cx).mode.is_dark();
    let design_spec = a.effective_design(dark);
    let _resolved = crate::design::resolve::ResolvedDesign::apply(&a, dark, cx);
    crate::glass::apply_surface(&a.glass, design_spec.surface.as_ref(), cx);
    let (a_ui_font, a_mono_font) = (a.ui_font.clone(), a.mono_font.clone());
    cx.set_global(a);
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
        let _ = crate::util::write_json_atomic(&path, &s, false);
    }
    cx.set_global(s);
}

/// Fine-grained UI visibility & feature toggles so users can keep FolderFox as
/// minimal or as feature-rich as they prefer.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Internal schema version for one-time UI layout migrations.
    pub layout_version: u8,
    /// Show the left Sidebar.
    pub show_sidebar: bool,
    /// Show the compact tool-icon dock at the bottom of the Sidebar.
    pub show_sidebar_tools: bool,
    /// Tab look: "browser" (rounded tab grown out of the toolbar), "pills"
    /// (capsules) or "vertical" (a tab list at the top of the sidebar, no top
    /// tab strip).
    pub tab_style: String,
    /// A collapsed sidebar is a strip of place icons that slides the full
    /// panel out over the files on hover; off = the classic tool rail.
    pub sidebar_hover: bool,
    /// The command bar (new, cut, copy, sort, view...) over the files; off =
    /// the folder title with a few icons and the old toolbar buttons.
    pub command_bar: bool,
    /// File operations behind a toolbar button; off = a panel under the files.
    pub ops_button: bool,
    /// Show the bottom Status Bar.
    pub show_status_bar: bool,
    /// Show the clickable Git branch pill in the Status Bar.
    pub show_status_git: bool,
    /// Downloads of the plugins in the status bar and on the taskbar button.
    pub show_downloads: bool,
    /// The "Загрузки" tab and its history.
    /// Show the dedicated "Загрузки" tab in the UI.
    pub downloads_tab: bool,
    /// Record plugin download history in the background (migrated from legacy
    /// `downloads_tab = false` opt-out on upgrade from `layout_version < 4`).
    pub record_downloads: bool,
    /// Messages when a download starts, ends or fails.
    pub download_notes: bool,
    /// Show file metadata hover card near the cursor.
    pub hover_cards: bool,
    /// Show the expected move/copy destination under the drag preview label.
    pub drag_action_hint: bool,
    /// Subtle alternating row tint in the Details and List views.
    #[serde(default)]
    pub zebra_rows: bool,
    /// Hide file names under tiles in Grid/Photo view; the tooltip still shows the name.
    #[serde(default)]
    pub grid_hide_labels: bool,
    /// Feature toggles (hide unwanted buttons across toolbar, sidebar, and RMB):
    pub feat_git: bool,
    /// Ask for names, passwords and key passphrases git needs.
    pub feat_git_ask: bool,
    pub feat_disk_usage: bool,
    pub feat_shelf: bool,
    pub feat_tags: bool,
    pub feat_organizer: bool,
    pub feat_clouds: bool,
    /// Receiving files over LocalSend (LAN). Off by default (opens a listening port).
    pub feat_localsend: bool,
    /// Plain/explicit-TLS FTP profiles in the cloud dialog. Off by default.
    pub feat_ftp: bool,
    pub feat_dupes: bool,
    pub feat_terminal: bool,
    pub feat_recycle: bool,
    pub feat_quicklook: bool,
    /// WSL distributions in the sidebar (Windows).
    pub feat_wsl: bool,
    /// "Convert to" in the file context menu.
    pub feat_convert: bool,
    /// "New file" (text, Markdown, templates...) in the folder context menu.
    pub feat_new_file: bool,
    /// "Open file location" for shortcuts, links and search hits.
    pub feat_open_location: bool,
    /// Applications of the file type in "Open with".
    pub feat_open_with: bool,
    /// Photo folders of an Immich account open as a timeline.
    pub feat_timeline: bool,
    /// The disk analyzer shows rings instead of the map.
    pub disk_rings: bool,
    /// ... and colours by age instead of contents.
    pub disk_by_age: bool,
    /// "Run as administrator" in the context menu (Windows).
    pub feat_run_as_admin: bool,
    /// "Pin to Start" in the context menu (Windows).
    pub feat_pin_start: bool,
    /// Toolbar action buttons: order, visibility, separators and custom commands.
    #[serde(default)]
    pub toolbar: folderfox_core::toolbar::ToolbarLayout,
    /// Home page: "Quick access" section.
    #[serde(default = "default_true")]
    pub home_quick_access: bool,
    /// Home page: "Pinned" section.
    #[serde(default = "default_true")]
    pub home_pinned: bool,
    /// Home page: "Clouds & network" section.
    #[serde(default = "default_true")]
    pub home_clouds: bool,
    /// Home page: "Recent folders" section.
    #[serde(default = "default_true")]
    pub home_recent: bool,
    /// Home page: "Storage" section.
    #[serde(default = "default_true")]
    pub home_storage: bool,
    /// Drives hidden from the sidebar (paths as shown in the drive list).
    #[serde(default)]
    pub hidden_drives: Vec<String>,
}


impl Default for UiConfig {
    fn default() -> Self {
        Self::standard()
    }
}

impl UiConfig {
    pub fn all() -> Self {
        Self {
            layout_version: 4,
            show_sidebar: true,
            show_sidebar_tools: true,
            tab_style: "browser".into(),
            sidebar_hover: true,
            command_bar: true,
            ops_button: true,
            show_status_bar: true,
            show_status_git: true,
            show_downloads: true,
            downloads_tab: true,
            record_downloads: true,
            download_notes: true,
            hover_cards: true,
            drag_action_hint: true,
            zebra_rows: false,
            grid_hide_labels: false,
            feat_git: true,
            feat_git_ask: true,
            feat_disk_usage: true,
            feat_shelf: true,
            feat_tags: true,
            feat_organizer: true,
            feat_clouds: true,
            feat_localsend: false,
            feat_ftp: false,
            feat_dupes: true,
            feat_terminal: true,
            feat_recycle: true,
            feat_quicklook: true,
            feat_wsl: true,
            feat_convert: true,
            feat_new_file: true,
            feat_open_location: true,
            feat_open_with: true,
            feat_timeline: true,
            disk_rings: false,
            disk_by_age: false,
            feat_run_as_admin: true,
            feat_pin_start: true,
            toolbar: folderfox_core::toolbar::ToolbarLayout::default(),
            home_quick_access: true,
            home_pinned: true,
            home_clouds: true,
            home_recent: true,
            home_storage: true,
            hidden_drives: Vec::new(),
        }
    }

    pub fn standard() -> Self {
        Self {
            layout_version: 4,
            show_sidebar: true,
            show_sidebar_tools: true,
            tab_style: "browser".into(),
            sidebar_hover: true,
            command_bar: true,
            ops_button: true,
            show_status_bar: true,
            show_status_git: true,
            show_downloads: true,
            downloads_tab: true,
            record_downloads: true,
            download_notes: true,
            hover_cards: true,
            drag_action_hint: true,
            zebra_rows: false,
            grid_hide_labels: false,
            feat_git: true,
            feat_git_ask: true,
            feat_disk_usage: true,
            feat_shelf: true,
            feat_tags: true,
            feat_organizer: false,
            feat_clouds: true,
            feat_localsend: false,
            feat_ftp: false,
            feat_dupes: false,
            feat_terminal: true,
            feat_recycle: true,
            feat_quicklook: true,
            feat_wsl: true,
            feat_convert: true,
            feat_new_file: true,
            feat_open_location: true,
            feat_open_with: true,
            feat_timeline: true,
            disk_rings: false,
            disk_by_age: false,
            feat_run_as_admin: true,
            feat_pin_start: true,
            toolbar: folderfox_core::toolbar::ToolbarLayout::default(),
            home_quick_access: true,
            home_pinned: true,
            home_clouds: true,
            home_recent: true,
            home_storage: true,
            hidden_drives: Vec::new(),
        }
    }

    /// Scenario preset for photo & document review: preview/Quick Look, tags,
    /// conversions and timeline enabled without developer/Git clutter.
    pub fn media() -> Self {
        Self {
            feat_git: false,
            show_status_git: false,
            feat_terminal: false,
            feat_disk_usage: true,
            feat_shelf: true,
            feat_tags: true,
            feat_convert: true,
            feat_quicklook: true,
            feat_timeline: true,
            ..Self::standard()
        }
    }

    pub fn minimal() -> Self {
        Self {
            layout_version: 4,
            show_sidebar: true,
            show_sidebar_tools: false,
            tab_style: "browser".into(),
            sidebar_hover: true,
            command_bar: true,
            ops_button: true,
            show_status_bar: true,
            show_status_git: false,
            show_downloads: true,
            downloads_tab: true,
            record_downloads: true,
            download_notes: true,
            hover_cards: true,
            drag_action_hint: true,
            zebra_rows: false,
            grid_hide_labels: false,
            feat_git: false,
            feat_git_ask: true,
            feat_disk_usage: false,
            feat_shelf: false,
            feat_tags: false,
            feat_organizer: false,
            feat_clouds: false,
            feat_localsend: false,
            feat_ftp: false,
            feat_dupes: false,
            feat_terminal: true,
            feat_recycle: true,
            feat_quicklook: true,
            feat_wsl: true,
            feat_convert: true,
            feat_new_file: true,
            feat_open_location: true,
            feat_open_with: true,
            feat_timeline: true,
            disk_rings: false,
            disk_by_age: false,
            feat_run_as_admin: true,
            feat_pin_start: true,
            toolbar: folderfox_core::toolbar::ToolbarLayout::default(),
            home_quick_access: true,
            home_pinned: true,
            home_clouds: true,
            home_recent: true,
            home_storage: true,
            hidden_drives: Vec::new(),
        }
    }
}

/// Comparison key of a drive path: exact on Linux, case-insensitive without a
/// trailing separator on Windows.
fn drive_key(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        raw.trim_end_matches(['\\', '/']).to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

impl UiConfig {
    /// Whether `path` is hidden from the sidebar drive list.
    pub fn is_drive_hidden(&self, path: &std::path::Path) -> bool {
        let key = drive_key(path);
        self.hidden_drives.iter().any(|entry| drive_key(std::path::Path::new(entry)) == key)
    }

    /// Hides `path` from the sidebar, or shows it again when already hidden.
    pub fn toggle_hidden_drive(&mut self, path: &std::path::Path) {
        let key = drive_key(path);
        if let Some(pos) = self
            .hidden_drives
            .iter()
            .position(|entry| drive_key(std::path::Path::new(entry)) == key)
        {
            self.hidden_drives.remove(pos);
        } else {
            self.hidden_drives.push(path.to_string_lossy().into_owned());
        }
    }
}

fn default_true() -> bool {
    true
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
            sanitize_rename: default_true(),
            copy_path_format: "raw".into(),
            size_in_kb: false,
            terminal: String::new(),
            folder_target: "tab".into(),
            show_perf: cfg!(feature = "dev"),
            keep_in_tray: false,
            catch_explorer: false,
            icon_pack: String::new(),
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

/// Formats a path for clipboard "Copy path" according to `fmt` ("raw" | "quoted" | "forward_slash").
pub fn format_copy_path(path: &std::path::Path, fmt: &str) -> String {
    let raw = path.to_string_lossy();
    match fmt {
        "quoted" => format!("\"{}\"", raw.replace('"', "\\\"")),
        "forward_slash" => raw.replace('\\', "/"),
        _ => raw.into_owned(),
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
/// and waits for any already in-flight background write to finish.
pub fn flush_general_save() {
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
mod preview_settings_tests {
    use super::{PreviewSettings, load_preview_settings_from};

    #[test]
    fn corrupt_preview_json_is_backed_up_before_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preview.json");
        std::fs::write(&file, "{not json").unwrap();
        let loaded = load_preview_settings_from(&file);
        assert_eq!(loaded, PreviewSettings::default());
        assert!(!file.exists(), "broken preview settings must be moved aside");
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("preview.json.corrupt-"))
            .count();
        assert_eq!(backups, 1);
    }

    #[test]
    fn unreadable_preview_json_is_marked_and_never_overwritten_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preview.json");
        let original = [0xff, 0xfe, 0x80];
        std::fs::write(&file, original).unwrap();

        let loaded = load_preview_settings_from(&file);
        assert_eq!(loaded, PreviewSettings::default());
        assert!(folderfox_core::config::is_unreadable(&file));
        assert_eq!(std::fs::read(&file).unwrap(), original);
        assert!(crate::util::write_json_atomic(&file, &loaded, false).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), original);
        folderfox_core::config::clear_unreadable(&file);
    }
}

#[cfg(test)]
mod appearance_default_tests {
    use super::Appearance;

    #[test]
    fn accent_defaults_to_system_only_when_unset() {
        assert_eq!(Appearance::default().with_defaults(None).accent.as_deref(), Some("system"));
        let raw = r#"{"mode":"dark"}"#;
        let a: Appearance = serde_json::from_str(raw).unwrap();
        assert_eq!(a.with_defaults(Some(raw)).accent.as_deref(), Some("system"));
        // An explicit null ("as in the theme") and an explicit colour are kept.
        let raw = r#"{"accent":null}"#;
        let a: Appearance = serde_json::from_str(raw).unwrap();
        assert_eq!(a.with_defaults(Some(raw)).accent, None);
        let raw = r#"{"accent":"8b5cf6"}"#;
        let a: Appearance = serde_json::from_str(raw).unwrap();
        assert_eq!(a.with_defaults(Some(raw)).accent.as_deref(), Some("8b5cf6"));
    }

    #[test]
    fn settings_schema_unreadable_appearance_is_marked_and_never_overwritten_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("appearance.json");
        let original = [0xff, 0xfe, 0x80];
        std::fs::write(&file, original).unwrap();

        let loaded = super::load_appearance_from(&file);
        assert_eq!(loaded.mode, "");
        assert_eq!(loaded.accent.as_deref(), Some("system"));
        assert_eq!(loaded.dark_preset.as_deref(), Some("carbon"));
        assert!(folderfox_core::config::is_unreadable(&file));
        assert_eq!(std::fs::read(&file).unwrap(), original);
        // Saving defaults must not clobber the unreadable file.
        assert!(crate::util::write_json_atomic(&file, &loaded, false).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), original);
        folderfox_core::config::clear_unreadable(&file);
    }

    #[test]
    fn settings_schema_corrupt_appearance_is_backed_up_before_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("appearance.json");
        std::fs::write(&file, "{not json").unwrap();
        let loaded = super::load_appearance_from(&file);
        assert_eq!(loaded.dark_preset.as_deref(), Some("carbon"));
        assert!(!file.exists(), "broken appearance must be moved aside");
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("appearance.json.corrupt-"))
            .count();
        assert_eq!(backups, 1);
    }

    #[test]
    fn dark_defaults_to_carbon_only_when_unset() {
        // No file: Carbon in dark, light untouched.
        let a = Appearance::default().with_defaults(None);
        assert_eq!(a.preset_of(true), Some("carbon"));
        assert_eq!(a.preset_of(false), None);
        // File without the key.
        let raw = r#"{"mode":"dark"}"#;
        let a: Appearance = serde_json::from_str(raw).unwrap();
        assert_eq!(a.with_defaults(Some(raw)).preset_of(true), Some("carbon"));
        // Explicit null and explicit preset are kept.
        let raw = r#"{"mode":"dark","dark_preset":null}"#;
        let a: Appearance = serde_json::from_str(raw).unwrap();
        assert_eq!(a.with_defaults(Some(raw)).preset_of(true), None);
        let raw = r#"{"dark_preset":"graphite","light_preset":"x"}"#;
        let a: Appearance = serde_json::from_str(raw).unwrap();
        let a = a.with_defaults(Some(raw));
        assert_eq!(a.preset_of(true), Some("graphite"));
        assert_eq!(a.preset_of(false), Some("x"));
    }
}

#[cfg(test)]
mod general_save_tests {
    use super::{
        GENERAL_WRITE_LOCK, General, flush_general_save, schedule_general_save, write_general_generation,
    };
    use core::prelude::v1::test;

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn read_editor(path: &std::path::Path) -> String {
        let text = std::fs::read_to_string(path).unwrap();
        serde_json::from_str::<General>(&text).unwrap().editor
    }

    #[test]
    fn general_save_is_debounced_and_coalesces_to_the_latest_value() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("general.json");
        for editor in ["first", "second", "third"] {
            let mut g = General::default();
            g.editor = editor.into();
            schedule_general_save(path.clone(), g);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Ok(text) = std::fs::read_to_string(&path)
                && let Ok(g) = serde_json::from_str::<General>(&text)
                && g.editor == "third"
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "debounced save did not write the latest value"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // A later read still sees the last value, not an older queued one.
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert_eq!(read_editor(&path), "third");
    }

    #[test]
    fn flush_general_save_orders_against_older_saves_and_waits_for_the_write_lock() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("general.json");

        // An old job is in flight (its generation is already superseded).
        let mut old = General::default();
        old.editor = "old".into();
        let old_generation = schedule_general_save(path.clone(), old.clone());
        let mut latest = General::default();
        latest.editor = "latest".into();
        schedule_general_save(path.clone(), latest.clone());

        // An older write that still holds the old job must not clobber the flush.
        let _guard = GENERAL_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let flush_path = path.clone();
        let flusher = std::thread::spawn(move || flush_general_save());
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(!flush_path.exists(), "flush must wait for the write lock");
        drop(_guard);
        flusher.join().unwrap();
        assert_eq!(read_editor(&path), "latest");

        // A late older background write is ignored after the newer value is on disk.
        write_general_generation(&path, &old, old_generation);
        assert_eq!(read_editor(&path), "latest");
    }
}

#[cfg(test)]
mod tab_style_tests {
    use super::{General, UiConfig};

    #[test]
    fn vertical_tab_style_round_trips() {
        assert_eq!(UiConfig::default().tab_style, "browser");
        let mut general = General::default();
        general.ui.tab_style = "vertical".into();
        let json = serde_json::to_string(&general).unwrap();
        let back: General = serde_json::from_str(&json).unwrap();
        assert_eq!(back.ui.tab_style, "vertical");
        assert_eq!(back, general);

        let ui = UiConfig { tab_style: "vertical".into(), ..UiConfig::default() };
        let ui_back: UiConfig = serde_json::from_str(&serde_json::to_string(&ui).unwrap()).unwrap();
        assert_eq!(ui_back, ui);
    }
}

#[cfg(test)]
mod toolbar_settings_tests {
    use super::{General, UiConfig};
    use folderfox_core::toolbar::{ToolbarItem, ToolbarLayout};

    #[test]
    fn missing_toolbar_falls_back_to_default_layout() {
        // Settings files from before the toolbar customization have no key.
        let raw_ui = r#"{"tab_style":"pills","command_bar":false}"#;
        let ui: UiConfig = serde_json::from_str(raw_ui).unwrap();
        assert_eq!(ui.toolbar, ToolbarLayout::default());

        let raw_general = r#"{"search":"auto","ui":{"tab_style":"browser"}}"#;
        let general: General = serde_json::from_str(raw_general).unwrap();
        assert_eq!(general.ui.toolbar, ToolbarLayout::default());

        // A saved layout with a custom button survives a round trip.
        let mut custom = UiConfig::default();
        custom.toolbar.items.push(ToolbarItem::Separator);
        let json = serde_json::to_string(&custom).unwrap();
        let back: UiConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.toolbar, custom.toolbar);
    }

    #[test]
    fn old_settings_default_all_home_sections_on() {
        // Older settings files have no home_* keys at all.
        let raw_ui = r#"{"tab_style":"pills","show_sidebar":false}"#;
        let ui: UiConfig = serde_json::from_str(raw_ui).unwrap();
        assert!(ui.home_quick_access);
        assert!(ui.home_pinned);
        assert!(ui.home_clouds);
        assert!(ui.home_recent);
        assert!(ui.home_storage);

        let raw_general = r#"{"search":"auto","ui":{"tab_style":"browser"}}"#;
        let general: General = serde_json::from_str(raw_general).unwrap();
        assert!(general.ui.home_quick_access);
        assert!(general.ui.home_pinned);
        assert!(general.ui.home_clouds);
        assert!(general.ui.home_recent);
        assert!(general.ui.home_storage);

        // Explicitly disabled sections survive a round trip.
        let mut custom = UiConfig::default();
        custom.home_pinned = false;
        custom.home_storage = false;
        let back: UiConfig = serde_json::from_str(&serde_json::to_string(&custom).unwrap()).unwrap();
        assert!(back.home_quick_access && !back.home_pinned && back.home_clouds && back.home_recent && !back.home_storage);
    }

    #[test]
    fn clean_default_profile_and_legacy_removed_fields_ignored() {
        let def = UiConfig::default();
        assert_eq!(def, UiConfig::standard());
        assert!(!def.feat_organizer && !def.feat_dupes && !def.feat_localsend && !def.feat_ftp);

        // Existing user general.json containing removed legacy keys still deserializes cleanly.
        let legacy = r#"{"search":"auto","disk_search":true,"ui":{"layout_version":3,"downloads_tab":false,"feat_speedtest":true,"feat_propcols":true,"feat_organizer":true}}"#;
        let mut parsed: General = serde_json::from_str(legacy).unwrap();
        assert!(parsed.ui.feat_organizer, "existing user switch must be preserved");
        super::migrate_general(&mut parsed, true);
        assert_eq!(parsed.ui.layout_version, 4);
        assert!(!parsed.ui.record_downloads, "legacy downloads_tab=false opt-out must preserve history opt-out");
        assert!(parsed.first_run_prompted, "existing configs must not see the first-run prompt");
        assert_eq!(parsed.last_seen_version, "");
        assert!(parsed.show_whats_new);
    }

    #[test]
    fn fresh_default_config_has_unprompted_default_fm_and_missing_keys_are_safe() {
        // A brand-new install has no general.json and keeps `first_run_prompted = false`.
        let mut fresh = General::default();
        assert!(!fresh.first_run_prompted);
        assert!(!super::migrate_general(&mut fresh, false));
        assert!(!fresh.first_run_prompted);

        // Older general.json files without the new keys deserialize cleanly;
        // migration marks them as already prompted.
        let legacy = r#"{"search":"auto","auto_update":true}"#;
        let mut parsed: General = serde_json::from_str(legacy).unwrap();
        assert!(parsed.show_whats_new);
        assert_eq!(parsed.last_seen_version, "");
        assert!(!parsed.first_run_prompted);
        assert!(super::migrate_general(&mut parsed, true));
        assert!(parsed.first_run_prompted);

        // An explicit saved prompt state round-trips.
        let raw = r#"{"first_run_prompted":true,"show_whats_new":false,"last_seen_version":"0.7.1"}"#;
        let parsed: General = serde_json::from_str(raw).unwrap();
        assert!(parsed.first_run_prompted);
        assert!(!parsed.show_whats_new);
        assert_eq!(parsed.last_seen_version, "0.7.1");
    }

    #[test]
    fn existing_profile_without_general_json_is_detected_and_prompted() {
        assert!(!super::profile_had_existing_config(false, false, false));
        // An existing user with session.json or appearance.json but no general.json.
        assert!(super::profile_had_existing_config(false, true, false));
        assert!(super::profile_had_existing_config(false, false, true));
        assert!(super::profile_had_existing_config(true, false, false));

        let mut saved = General::default();
        let had_existing = super::profile_had_existing_config(false, true, false);
        assert!(super::migrate_general(&mut saved, had_existing));
        assert!(saved.first_run_prompted, "existing profile must not be nagged with first-run prompt");

        // had_existing_config is in-memory only and never serialized.
        saved.had_existing_config = had_existing;
        let json = serde_json::to_string(&saved).unwrap();
        assert!(!json.contains("had_existing_config"));
        let round_trip: General = serde_json::from_str(&json).unwrap();
        assert!(!round_trip.had_existing_config);
    }
}

#[cfg(test)]
mod hidden_drives_tests {
    use super::UiConfig;
    use std::path::Path;

    #[test]
    fn toggle_and_check_hidden_drives() {
        let mut ui = UiConfig::default();
        assert!(!ui.is_drive_hidden(Path::new("/mnt/data")));
        ui.toggle_hidden_drive(Path::new("/mnt/data"));
        assert!(ui.is_drive_hidden(Path::new("/mnt/data")));
        assert!(!ui.is_drive_hidden(Path::new("/mnt/other")));
        assert_eq!(ui.hidden_drives, vec!["/mnt/data".to_string()]);
        ui.toggle_hidden_drive(Path::new("/mnt/data"));
        assert!(!ui.is_drive_hidden(Path::new("/mnt/data")));
        assert!(ui.hidden_drives.is_empty());
        // A missing key in older settings keeps every drive visible.
        let old: UiConfig = serde_json::from_str(r#"{"tab_style":"browser"}"#).unwrap();
        assert!(old.hidden_drives.is_empty());
        ui.toggle_hidden_drive(Path::new("/media/usb"));
        let back: UiConfig = serde_json::from_str(&serde_json::to_string(&ui).unwrap()).unwrap();
        assert!(back.is_drive_hidden(Path::new("/media/usb")));
    }

    #[cfg(windows)]
    #[test]
    fn windows_drive_keys_ignore_case_and_trailing_separator() {
        let mut ui = UiConfig::default();
        ui.toggle_hidden_drive(Path::new("D:\\"));
        assert!(ui.is_drive_hidden(Path::new("d:\\")));
        assert!(ui.is_drive_hidden(Path::new("D:")));
        assert!(!ui.is_drive_hidden(Path::new("E:\\")));
    }
}

#[cfg(test)]
mod resilient_config_tests {
    use super::{Appearance, General, migrate_appearance_in};
    use crate::design::style::ContrastPolicy;

    #[test]
    fn general_json_recovers_one_bad_field_without_wiping_others() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("general.json");
        std::fs::write(
            &file,
            r#"{"search":"builtin","disk_queue_max_per_disk":"oops","keep_log":false,"ui":{"tab_style":"vertical"}}"#,
        )
        .unwrap();
        let (loaded, recovered) =
            folderfox_core::config::load_json_field_resilient::<General>(&file);
        assert_eq!(loaded.search, "builtin");
        assert!(!loaded.keep_log);
        assert_eq!(loaded.ui.tab_style, "vertical");
        assert_eq!(loaded.disk_queue_max_per_disk, 1);
        assert_eq!(recovered, vec!["disk_queue_max_per_disk".to_string()]);
        assert!(file.exists(), "recoverable general.json must not be moved aside");
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .count();
        assert_eq!(backups, 0);
    }

    #[test]
    fn legacy_appearance_glass_and_presets_migrate() {
        let raw = r#"{"mode":"dark","dark_preset":"graphite","light_preset":"nord-light","glass":{"on":true}}"#;
        let raw_val: serde_json::Value = serde_json::from_str(raw).unwrap();
        let mut saved: Appearance = serde_json::from_str(raw).unwrap();
        let themes = tempfile::tempdir().unwrap();
        let changed = migrate_appearance_in(&mut saved, Some(&raw_val), Some(themes.path()));
        assert!(changed);
        assert_eq!(saved.dark_preset.as_deref(), Some("user:Графит"));
        assert_eq!(saved.light_preset.as_deref(), Some("user:Nord Light"));
        assert_eq!(saved.glass.contrast_policy, ContrastPolicy::Protect);
        assert!(themes.path().join("migrated-graphite.json").exists());
        assert!(themes.path().join("migrated-nord-light.json").exists());
        let migrated = crate::themes::parse_theme(
            &std::fs::read_to_string(themes.path().join("migrated-graphite.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(migrated.colors, [0x1e1f22, 0x2b2d30, 0xdfe1e5, 0x9ea1a6, 0x393b40, 0x35373b]);
        assert_eq!(migrated.accent, Some(0xe98766));
    }

    #[test]
    fn new_profile_defaults_to_warn_and_explicit_policy_is_kept() {
        let fresh = Appearance::default().with_defaults(None);
        assert_eq!(fresh.glass.contrast_policy, ContrastPolicy::Warn);

        let raw = r#"{"mode":"dark","dark_preset":"carbon","glass":{"on":true,"contrast_policy":"warn"}}"#;
        let raw_val: serde_json::Value = serde_json::from_str(raw).unwrap();
        let mut saved: Appearance = serde_json::from_str(raw).unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert!(!migrate_appearance_in(&mut saved, Some(&raw_val), Some(dir.path())));
        assert_eq!(saved.glass.contrast_policy, ContrastPolicy::Warn);

        let raw_default = r#"{"mode":"dark","dark_preset":"carbon","glass":{"on":false}}"#;
        let raw_default_val: serde_json::Value = serde_json::from_str(raw_default).unwrap();
        let mut saved_default: Appearance = serde_json::from_str(raw_default).unwrap();
        assert!(!migrate_appearance_in(&mut saved_default, Some(&raw_default_val), Some(dir.path())));
        assert_eq!(saved_default.glass.contrast_policy, ContrastPolicy::Warn);
    }

    #[test]
    fn invalid_accent_and_partial_optional_design_recover_without_data_loss() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("appearance.json");
        std::fs::write(
            &file,
            r#"{
                "mode": "dark",
                "accent": 42,
                "dark_preset": "carbon",
                "design": {
                    "layout": {
                        "radius": "broken",
                        "density": "compact",
                        "islands_gap": 8.0
                    },
                    "surface": {
                        "rim": 0.5
                    }
                }
            }"#,
        )
        .unwrap();
        let (loaded, _raw, recovered) = super::load_appearance_with_meta(&file);
        assert_eq!(loaded.accent.as_deref(), Some("system"), "invalid accent must restore system default");
        assert!(recovered.contains(&"accent".to_string()));
        assert!(recovered.contains(&"design.layout.radius".to_string()));
        let design = loaded.design.expect("valid sibling fields in Option<DesignSpec> must survive");
        let layout = design.layout.expect("valid layout siblings must survive");
        assert_eq!(layout.density, crate::design::style::Density::Compact);
        assert_eq!(layout.islands_gap, 8.0);
        assert_eq!(design.surface.expect("surface must survive").rim, 0.5);

        // Explicit null accent is still preserved (not treated as invalid).
        let file_null = dir.path().join("appearance-null.json");
        std::fs::write(&file_null, r#"{"mode":"dark","accent":null,"dark_preset":"carbon"}"#).unwrap();
        let (loaded_null, _, recovered_null) = super::load_appearance_with_meta(&file_null);
        assert!(recovered_null.is_empty());
        assert_eq!(loaded_null.accent, None);
    }
}
