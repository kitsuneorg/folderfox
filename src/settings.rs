//! Settings dialog (Ctrl+,): every command with its keys; click a key or "+"
//! and press the new combination to rebind it.

use crate::ui::ButtonA11y as _;
use crate::i18n::{tr, trf};
use std::rc::Rc;
use std::sync::Arc;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::keymap;
use crate::likes_store::{CatalogSort, LikeKind};

#[path = "settings_schema.rs"]
mod schema;
#[path = "settings_pages.rs"]
mod pages;
use pages::Page;
pub use schema::*;


/// Post-import restart waits for running transfers instead of aborting them.
fn restart_blocked_note(active_jobs: bool) -> Option<&'static str> {
    active_jobs.then(|| tr("Сначала дождитесь конца файловых операций"))
}

/// Supplement the searchable rows with links for custom controls and common aliases.
/// Reuse existing Russian captions as keywords so the translation table covers them.
const SEARCH_LINKS: &[(Page, &str, &str, &str)] = &[
    (Page::General, "Список файлов", "Файлы", "files view hidden extensions columns"),
    (Page::General, "Язык интерфейса", "Язык / Language", "language locale"),
    (Page::General, "Мышь и прокрутка", "Плавный масштаб файлов", "behavior mouse gestures scroll zoom"),
    (Page::General, "Формат копирования пути", "Копирование", "copy path format clipboard raw quoted forward slash"),
    (Page::General, "Показывать все размеры в КБ", "Размеры папок в списке", "size in kb kilobytes file size"),
    (Page::General, "Переименование", "Автоочистка запрещённых символов при переименовании", "rename sanitize"),
    (Page::Look, "Тема и палитра", "Цвета и скругление", "appearance theme dark light colors palette"),
    (Page::Look, "Масштаб и набор иконок", "Шрифты", "scale icons dpi fonts"),
    (Page::Look, "Стекло и металл", "Движение", "glass blur opacity motion animation"),
    (Page::Workspace, "Панели и элементы окна", "Вид вкладок", "interface layout panels sidebar tabs modules"),
    (Page::Workspace, "Облака", "Места и сеть", "cloud webdav nextcloud sftp immich cloudreve network"),
    (Page::Workspace, "Команды меню", "Открыть с помощью", "context menu right click open with"),
    (Page::Workspace, "Пользовательские действия", "Команды меню", "custom actions commands context menu"),
    (Page::Files, "Создание архивов", "Распаковка", "archives zip rar 7z extract compression"),
    (Page::Files, "Конвертация", "Путь к ffmpeg (пусто — найти в PATH)", "convert ffmpeg quality"),
    (Page::Files, "Что показывать", "Тяжёлые файлы", "preview pdf video audio images raw size limit"),
    (Page::Files, "Вокруг предпросмотра", "Быстрый просмотр: автозапуск", "quick look autoplay"),
    (Page::Files, "Поиск по диску (Ctrl+E)", "Диски в индексе", "search engine index everything locate fzf"),
    (Page::Extensions, "Плагины", "Плагины", "plugins extensions addons"),
    (Page::Extensions, "Скачать ffmpeg, mpv, fzf", "внешние программы", "programs download tools ffmpeg mpv fzf"),
    (Page::System, "Файловые операции и очередь дисков", "Очередь операций по дискам", "copy disk queue recycle bin"),
    (Page::System, "Файловый менеджер по умолчанию", "Фоновый режим", "system integration explorer default tray"),
    (Page::System, "Перенос настроек", "Диагностика", "import export portable diagnostics"),
    (Page::System, "Обновления", "Тихие фоновые обновления", "automatic updates mirror proxy"),
    (Page::Extensions, "Редактор кода", "Терминал", "developer editor terminal git debug"),
    (Page::Keys, "Горячие клавиши", "Найти команду", "keyboard shortcuts hotkeys bindings"),
    (Page::About, "Обновления", "О программе", "about version updates"),
    (Page::About, "Сообщить о проблеме", "Диагностика", "report bug feedback"),
];

/// Look up both source and translated labels regardless of the active locale.
fn matches_setting(text: &'static str, query: &str) -> bool {
    static EN: std::sync::LazyLock<std::collections::HashMap<&str, &str>> = std::sync::LazyLock::new(|| {
        include_str!("../i18n/en.tsv").lines().filter_map(|line| line.split_once('\t')).collect()
    });
    let has = |s: &str| s.to_lowercase().contains(query);
    has(text) || has(tr(text)) || EN.get(text).is_some_and(|en| has(en))
}

fn matches_command(id: &str, query: &str) -> bool {
    static LABELS: std::sync::LazyLock<std::collections::HashMap<&str, &str>> = std::sync::LazyLock::new(|| {
        keymap::actions().into_iter().map(|def| (def.id, def.label)).collect()
    });
    LABELS.get(id).is_some_and(|label| matches_setting(label, query))
}

/// The key being recorded: a command and which of its keys (None = a new one).
#[derive(Clone, Copy, PartialEq)]
struct Capture {
    id: &'static str,
    index: Option<usize>,
}

/// Logical size of the icons in the icon pack preview.
const PACK_PREVIEW_PX: u32 = 32;

/// Current layout of an effective design spec, with a safe fallback.
fn design_layout_or_default(
    spec: &crate::design::style::DesignSpec,
) -> crate::design::style::DesignLayout {
    spec.layout.clone().unwrap_or_default()
}

fn with_design_layout(
    a: &mut Appearance,
    dark: bool,
    change: impl FnOnce(&mut crate::design::style::DesignLayout),
) {
    let mut spec = a.effective_design(dark);
    let mut layout = design_layout_or_default(&spec);
    change(&mut layout);
    spec.layout = Some(layout);
    a.design = Some(spec);
}

fn appearance_with_layout(
    current: &Appearance,
    dark: bool,
    change: impl FnOnce(&mut crate::design::style::DesignLayout),
) -> Appearance {
    let mut next = current.clone();
    with_design_layout(&mut next, dark, change);
    next
}

/// Synthesizes a `DesignSurface` from the legacy `Glass` settings, preserving
/// each preset's built-in default opacity when `g.opacity` is `None`.
fn surface_from_glass(g: &crate::glass::Glass, dark: bool) -> crate::design::style::DesignSurface {
    use crate::design::style::{DesignSurface, SurfaceMode};
    let mut surface = DesignSurface::default();
    if g.on {
        surface.mode = match g.effective_preset() {
            "mica" => SurfaceMode::Mica,
            "wallpaper" => SurfaceMode::Wallpaper,
            "chrome" | "aluminium" => SurfaceMode::Solid,
            _ => SurfaceMode::Blur,
        };
        surface.opacity = g
            .opacity
            .unwrap_or_else(|| crate::glass::default_opacity(g, dark))
            .clamp(0.0, 1.0);
        if g.preset == "custom" {
            let trimmed = g.tint.trim().trim_start_matches('#');
            if trimmed.len() == 6 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                surface.tint_top = Some(format!("#{trimmed}"));
            }
        }
        surface.tint_bottom = g.tint_bottom.clone();
        surface.rim = g.rim.clamp(0.0, 1.0);
        surface.solid_files = g.solid_files;
        surface.contrast_policy = g.contrast_policy;
    } else {
        surface.mode = SurfaceMode::Solid;
        surface.opacity = 1.0;
        surface.tint_top = None;
        surface.tint_bottom = None;
        surface.rim = 0.0;
        surface.solid_files = false;
        surface.contrast_policy = g.contrast_policy;
    }
    surface
}

/// Applies an explicit surface override into `Appearance::design.surface`
/// starting from the effective surface (theme or legacy `Glass`), so user edits
/// in the Appearance Studio (including turning off theme glass, setting `Warn`,
/// `rim = 0`, `solid_files = false`, or `opacity = 0`) cleanly override the theme.
fn with_design_surface(
    a: &mut Appearance,
    dark: bool,
    change: impl FnOnce(&mut crate::design::style::DesignSurface),
) {
    let mut spec = a.effective_design(dark);
    let mut surface = spec
        .surface
        .clone()
        .unwrap_or_else(|| surface_from_glass(&a.glass, dark));
    change(&mut surface);
    spec.surface = Some(surface);
    a.design = Some(spec);
}

/// Captures the effective surface + layout snapshot for both Theme Export and
/// Theme Publish, including legacy `Glass` settings or `Appearance::radius`
/// even when `Appearance::design` was not explicitly populated yet.
fn effective_export_design(
    a: &Appearance,
    dark: bool,
) -> Option<crate::design::style::DesignSpec> {
    let mut spec = a.effective_design(dark);
    if spec.surface.is_none() && a.glass.on {
        spec.surface = Some(surface_from_glass(&a.glass, dark));
    }
    if spec.layout.is_none()
        && let Some(r) = a.radius
    {
        let mut layout = crate::design::style::DesignLayout::default();
        layout.radius = r.clamp(0.0, crate::design::style::MAX_RADIUS);
        spec.layout = Some(layout);
    }
    (!spec.is_empty()).then_some(spec)
}

/// One user-facing setting that differs from its default value.
#[derive(Clone, Debug, PartialEq)]
pub struct ChangedSetting {
    pub id: &'static str,
    pub page: Page,
    pub label: &'static str,
    pub current_summary: String,
    pub default_summary: String,
    pub reset: ChangedReset,
}

/// Key that resets exactly one setting back to its default value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangedReset {
    General(&'static str),
    Ui(&'static str),
    Appearance(&'static str),
    Preview(&'static str),
}

fn bool_summary(value: bool) -> String {
    if value { tr("Включено").to_string() } else { tr("Выключено").to_string() }
}

fn mode_summary(mode: &str) -> String {
    match mode {
        "light" => tr("Светлая").to_string(),
        "dark" => tr("Тёмная").to_string(),
        _ => tr("Как в системе").to_string(),
    }
}

fn accent_summary(accent: Option<&str>) -> String {
    match accent {
        None => tr("Как в теме").to_string(),
        Some("system") => tr("Системный").to_string(),
        Some(hex) => format!("#{}", hex.trim_start_matches('#')),
    }
}

fn search_summary(key: &str) -> String {
    match key {
        "folderfox" => tr("Индекс FolderFox").to_string(),
        "index" => if cfg!(windows) { "Everything".into() } else { "locate".into() },
        "fzf" => "fzf".into(),
        "builtin" => tr("Обход папки").to_string(),
        _ => tr("Авто").to_string(),
    }
}

fn copy_format_summary(key: &str) -> String {
    match key {
        "quoted" => tr("В кавычках").to_string(),
        "forward_slash" => tr("Прямые слэши (/)").to_string(),
        _ => tr("Как есть").to_string(),
    }
}

fn folder_target_summary(key: &str) -> String {
    match key {
        "window" => tr("В новом окне").to_string(),
        _ => tr("В новой вкладке").to_string(),
    }
}

fn motion_summary(key: &str) -> String {
    match key {
        "on" => tr("Включены").to_string(),
        "off" => tr("Выключены").to_string(),
        _ => tr("Как в системе").to_string(),
    }
}

fn tab_style_summary(key: &str) -> String {
    match key {
        "pills" => tr("Капсулы").to_string(),
        "vertical" => tr("Вертикальные").to_string(),
        _ => tr("Встроенные").to_string(),
    }
}

fn language_summary(code: &str) -> String {
    crate::i18n::LANGUAGES
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, name)| (*name).to_string())
        .unwrap_or_else(|| code.to_string())
}

fn icon_pack_summary(pack: &str) -> String {
    match pack {
        "" => tr("Стандартный").to_string(),
        "builtin" => tr("Встроенные").to_string(),
        "system" => tr("Системный").to_string(),
        other => other.to_string(),
    }
}

fn theme_name(key: Option<&str>) -> String {
    match key {
        None => tr("Стандартная").to_string(),
        Some(key) => crate::themes::PRESETS
            .iter()
            .find(|p| p.key == key)
            .map(|p| tr(p.name).to_string())
            .unwrap_or_else(|| key.to_string()),
    }
}

fn radius_summary(radius: Option<f32>) -> String {
    match radius {
        Some(r) => format!("{} px", r.round()),
        None => tr("Как в теме").to_string(),
    }
}

fn font_summary(font: Option<&str>) -> String {
    match font {
        Some(f) if !f.trim().is_empty() => f.to_string(),
        _ => tr("Как в теме").to_string(),
    }
}

fn contrast_policy_summary(policy: crate::design::style::ContrastPolicy) -> String {
    use crate::design::style::ContrastPolicy;
    match policy {
        ContrastPolicy::Warn => tr("Предупреждать").to_string(),
        ContrastPolicy::Protect => tr("Защищать").to_string(),
        ContrastPolicy::HighContrast => tr("Высокий контраст").to_string(),
    }
}

fn design_summary(design: Option<&crate::design::style::DesignSpec>) -> String {
    match design {
        None => tr("Стандартный").to_string(),
        Some(d) => match (d.layout.is_some(), d.surface.is_some()) {
            (true, true) => tr("Стиль и поверхность").to_string(),
            (true, false) => tr("Стиль интерфейса").to_string(),
            (false, true) => tr("Поверхность окна").to_string(),
            (false, false) => tr("Стандартный").to_string(),
        },
    }
}

fn colors_summary(colors: &std::collections::BTreeMap<String, String>) -> String {
    if colors.is_empty() {
        tr("Нет").to_string()
    } else {
        trf("Своих цветов: {}", &[&colors.len()])
    }
}

fn off_summary(off: &std::collections::BTreeSet<String>) -> String {
    if off.is_empty() {
        tr("Все форматы").to_string()
    } else {
        trf("Скрыто форматов: {}", &[&off.len()])
    }
}

fn max_mb_summary(max_mb: u64) -> String {
    if max_mb == 0 {
        tr("Без ограничения").to_string()
    } else {
        trf("{} МБ", &[&max_mb])
    }
}

fn push_setting(
    out: &mut Vec<ChangedSetting>,
    id: &'static str,
    page: Page,
    label: &'static str,
    current_summary: String,
    default_summary: String,
    reset: ChangedReset,
) {
    out.push(ChangedSetting { id, page, label, current_summary, default_summary, reset });
}

/// Every user-facing setting that differs from the fresh-install defaults.
/// Internal bookkeeping fields (schema versions, first-run flags, columns,
/// plugins, archives, converters, mirrors) are intentionally ignored.
pub fn collect_changed_settings(
    g: &General,
    a: &Appearance,
    p: &PreviewSettings,
) -> Vec<ChangedSetting> {
    let dg = General::default();
    let da = Appearance::default().with_defaults(None);
    let dp = PreviewSettings::default();
    let mut out = Vec::new();

    macro_rules! general_bool {
        ($field:ident, $label:literal) => {
            if g.$field != dg.$field {
                push_setting(
                    &mut out,
                    stringify!($field),
                    Page::General,
                    $label,
                    bool_summary(g.$field),
                    bool_summary(dg.$field),
                    ChangedReset::General(stringify!($field)),
                );
            }
        };
    }
    macro_rules! ui_bool {
        ($field:ident, $label:literal) => {
            if g.ui.$field != dg.ui.$field {
                push_setting(
                    &mut out,
                    stringify!($field),
                    Page::Workspace,
                    $label,
                    bool_summary(g.ui.$field),
                    bool_summary(dg.ui.$field),
                    ChangedReset::Ui(stringify!($field)),
                );
            }
        };
    }
    macro_rules! preview_bool {
        ($field:ident, $label:literal) => {
            if p.$field != dp.$field {
                push_setting(
                    &mut out,
                    stringify!($field),
                    Page::Files,
                    $label,
                    bool_summary(p.$field),
                    bool_summary(dp.$field),
                    ChangedReset::Preview(stringify!($field)),
                );
            }
        };
    }

    if g.search != dg.search {
        push_setting(
            &mut out,
            "search",
            Page::Files,
            "Поиск по диску",
            search_summary(&g.search),
            search_summary(&dg.search),
            ChangedReset::General("search"),
        );
    }
    if g.language != dg.language {
        push_setting(
            &mut out,
            "language",
            Page::General,
            "Язык интерфейса",
            language_summary(&g.language),
            language_summary(&dg.language),
            ChangedReset::General("language"),
        );
    }
    if g.copy_path_format != dg.copy_path_format {
        push_setting(
            &mut out,
            "copy_path_format",
            Page::General,
            "Формат копирования пути",
            copy_format_summary(&g.copy_path_format),
            copy_format_summary(&dg.copy_path_format),
            ChangedReset::General("copy_path_format"),
        );
    }
    if g.folder_target != dg.folder_target {
        push_setting(
            &mut out,
            "folder_target",
            Page::General,
            "Открытие папок из других программ",
            folder_target_summary(&g.folder_target),
            folder_target_summary(&dg.folder_target),
            ChangedReset::General("folder_target"),
        );
    }
    if g.motion != dg.motion {
        push_setting(
            &mut out,
            "motion",
            Page::Look,
            "Анимации",
            motion_summary(&g.motion),
            motion_summary(&dg.motion),
            ChangedReset::General("motion"),
        );
    }
    if g.terminal != dg.terminal {
        let summary = |v: &str| {
            if v.trim().is_empty() { tr("Автоматически").to_string() } else { v.to_string() }
        };
        push_setting(
            &mut out,
            "terminal",
            Page::Extensions,
            "Терминал",
            summary(&g.terminal),
            summary(&dg.terminal),
            ChangedReset::General("terminal"),
        );
    }
    if g.editor != dg.editor {
        let summary = |v: &str| {
            if v.trim().is_empty() { tr("Нет").to_string() } else { v.to_string() }
        };
        push_setting(
            &mut out,
            "editor",
            Page::Extensions,
            "Редактор кода",
            summary(&g.editor),
            summary(&dg.editor),
            ChangedReset::General("editor"),
        );
    }
    if g.icon_pack != dg.icon_pack {
        push_setting(
            &mut out,
            "icon_pack",
            Page::Look,
            "Набор иконок",
            icon_pack_summary(&g.icon_pack),
            icon_pack_summary(&dg.icon_pack),
            ChangedReset::General("icon_pack"),
        );
    }
    if g.disk_queue_max_per_disk != dg.disk_queue_max_per_disk {
        push_setting(
            &mut out,
            "disk_queue_max_per_disk",
            Page::System,
            "Одновременных операций на один диск",
            g.disk_queue_max_per_disk.to_string(),
            dg.disk_queue_max_per_disk.to_string(),
            ChangedReset::General("disk_queue_max_per_disk"),
        );
    }

    general_bool!(fields_open, "Поля поиска всегда открыты");
    general_bool!(show_link_targets, "Показывать цель ссылок");
    general_bool!(show_hidden, "Показывать скрытые файлы");
    general_bool!(show_parent_row, "Строка перехода к родителю");
    general_bool!(sanitize_rename, "Автоочистка имён при переименовании");
    general_bool!(size_in_kb, "Показывать размеры в КБ");
    general_bool!(show_perf, "Показывать FPS и память");
    general_bool!(keep_in_tray, "Фоновый режим в трее");
    general_bool!(catch_explorer, "Перехватывать окна Проводника");
    general_bool!(own_context_menu, "Своё контекстное меню");
    general_bool!(menu_ahead, "Заранее искать программы меню");
    general_bool!(fast_recycle, "Быстрое удаление в корзину");
    general_bool!(disk_queue_enabled, "Очередь операций по дискам");
    if g.auto_update != dg.auto_update {
        push_setting(
            &mut out,
            "auto_update",
            Page::System,
            "Тихие фоновые обновления",
            bool_summary(g.auto_update),
            bool_summary(dg.auto_update),
            ChangedReset::General("auto_update"),
        );
    }
    general_bool!(show_whats_new, "Показывать «Что нового»");
    general_bool!(clipboard_files, "Копировать файлы как URI");
    general_bool!(mouse_gestures, "Жесты правой кнопкой мыши");
    general_bool!(list_scrollbar, "Полоса прокрутки списка");
    general_bool!(middle_autoscroll, "Автопрокрутка средней кнопкой");
    general_bool!(smooth_zoom, "Плавное масштабирование");
    general_bool!(keep_log, "Вести журнал для отчётов");
    general_bool!(smooth_scroll, "Плавная прокрутка колесом");
    general_bool!(folder_sizes, "Размеры папок в списке");
    general_bool!(show_extensions, "Показывать расширения файлов");
    general_bool!(cut_names_in_middle, "Сокращать имена в середине");
    general_bool!(empty_hints, "Подсказки в пустых папках");
    general_bool!(show_system, "Показывать системные файлы");
    general_bool!(localized_names, "Локализованные имена (desktop.ini)");
    general_bool!(adaptive_view, "Сетка для папок с фото");
    general_bool!(wide_preview, "Предпросмотр на широком экране");
    general_bool!(wide_dual, "Вторая панель на широком экране");

    if g.ui.tab_style != dg.ui.tab_style {
        push_setting(
            &mut out,
            "tab_style",
            Page::Workspace,
            "Вид вкладок",
            tab_style_summary(&g.ui.tab_style),
            tab_style_summary(&dg.ui.tab_style),
            ChangedReset::Ui("tab_style"),
        );
    }
    if g.ui.hidden_drives != dg.ui.hidden_drives {
        let summary = |v: &[String]| {
            if v.is_empty() {
                tr("Все диски").to_string()
            } else {
                trf("Скрыто дисков: {}", &[&v.len()])
            }
        };
        push_setting(
            &mut out,
            "hidden_drives",
            Page::Workspace,
            "Скрытые диски",
            summary(&g.ui.hidden_drives),
            summary(&dg.ui.hidden_drives),
            ChangedReset::Ui("hidden_drives"),
        );
    }

    ui_bool!(show_sidebar, "Боковая панель");
    ui_bool!(show_sidebar_tools, "Инструменты в боковой панели");
    ui_bool!(sidebar_hover, "Разворачивать боковую панель при наведении");
    ui_bool!(command_bar, "Панель команд над файлами");
    ui_bool!(ops_button, "Кнопка файловых операций");
    ui_bool!(show_status_bar, "Строка состояния");
    ui_bool!(show_status_git, "Ветка Git в строке состояния");
    ui_bool!(show_downloads, "Загрузки в строке состояния");
    ui_bool!(downloads_tab, "Вкладка «Загрузки»");
    ui_bool!(record_downloads, "Записывать историю загрузок");
    ui_bool!(download_notes, "Уведомления о загрузках");
    ui_bool!(hover_cards, "Карточка файла при наведении");
    ui_bool!(drag_action_hint, "Подсказка действия при перетаскивании");
    ui_bool!(zebra_rows, "Чередование строк");
    ui_bool!(grid_hide_labels, "Скрывать подписи в сетке");
    ui_bool!(feat_git, "Git");
    ui_bool!(feat_git_ask, "Спрашивать пароли Git");
    ui_bool!(feat_disk_usage, "Анализ занятого места");
    ui_bool!(feat_shelf, "Полка файлов");
    ui_bool!(feat_tags, "Метки");
    ui_bool!(feat_organizer, "Органайзер");
    ui_bool!(feat_clouds, "Облака и сеть");
    ui_bool!(feat_localsend, "LocalSend");
    ui_bool!(feat_ftp, "FTP");
    ui_bool!(feat_dupes, "Поиск дубликатов");
    ui_bool!(feat_terminal, "Терминал");
    ui_bool!(feat_recycle, "Корзина");
    ui_bool!(feat_quicklook, "Быстрый просмотр");
    ui_bool!(feat_wsl, "WSL");
    ui_bool!(feat_convert, "Конвертация");
    ui_bool!(feat_new_file, "Создание файлов");
    ui_bool!(feat_open_location, "Открыть расположение");
    ui_bool!(feat_open_with, "Открыть с помощью");
    ui_bool!(feat_timeline, "Лента Immich");
    ui_bool!(disk_rings, "Кольца в анализе диска");
    ui_bool!(disk_by_age, "Цвет по возрасту в анализе диска");
    ui_bool!(feat_run_as_admin, "Запуск от администратора");
    ui_bool!(feat_pin_start, "Закрепить в Пуске");
    ui_bool!(home_quick_access, "Главная: быстрый доступ");
    ui_bool!(home_pinned, "Главная: закреплённые");
    ui_bool!(home_clouds, "Главная: облака и сеть");
    ui_bool!(home_recent, "Главная: недавние папки");
    ui_bool!(home_storage, "Главная: хранилище");

    if a.mode != da.mode {
        push_setting(
            &mut out,
            "mode",
            Page::Look,
            "Тема оформления",
            mode_summary(&a.mode),
            mode_summary(&da.mode),
            ChangedReset::Appearance("mode"),
        );
    }
    if a.accent != da.accent {
        push_setting(
            &mut out,
            "accent",
            Page::Look,
            "Акцентный цвет",
            accent_summary(a.accent.as_deref()),
            accent_summary(da.accent.as_deref()),
            ChangedReset::Appearance("accent"),
        );
    }
    if a.dark_preset != da.dark_preset {
        push_setting(
            &mut out,
            "dark_preset",
            Page::Look,
            "Тёмная палитра",
            theme_name(a.dark_preset.as_deref()),
            theme_name(da.dark_preset.as_deref()),
            ChangedReset::Appearance("dark_preset"),
        );
    }
    if a.light_preset != da.light_preset {
        push_setting(
            &mut out,
            "light_preset",
            Page::Look,
            "Светлая палитра",
            theme_name(a.light_preset.as_deref()),
            theme_name(da.light_preset.as_deref()),
            ChangedReset::Appearance("light_preset"),
        );
    }
    if a.colors != da.colors {
        push_setting(
            &mut out,
            "colors",
            Page::Look,
            "Свои цвета",
            colors_summary(&a.colors),
            colors_summary(&da.colors),
            ChangedReset::Appearance("colors"),
        );
    }
    let default_layout_radius = crate::design::style::DesignLayout::default().radius;
    let effective_radius_override = a
        .design
        .as_ref()
        .and_then(|d| d.layout.as_ref())
        .map(|l| l.radius)
        .filter(|&r| (r - default_layout_radius).abs() > 0.01)
        .or(a.radius);
    if effective_radius_override != da.radius {
        push_setting(
            &mut out,
            "radius",
            Page::Look,
            "Скругление углов",
            radius_summary(effective_radius_override),
            radius_summary(da.radius),
            ChangedReset::Appearance("radius"),
        );
    }
    if a.ui_font != da.ui_font {
        push_setting(
            &mut out,
            "ui_font",
            Page::Look,
            "Шрифт интерфейса",
            font_summary(a.ui_font.as_deref()),
            font_summary(da.ui_font.as_deref()),
            ChangedReset::Appearance("ui_font"),
        );
    }
    if a.mono_font != da.mono_font {
        push_setting(
            &mut out,
            "mono_font",
            Page::Look,
            "Моноширинный шрифт",
            font_summary(a.mono_font.as_deref()),
            font_summary(da.mono_font.as_deref()),
            ChangedReset::Appearance("mono_font"),
        );
    }
    if a.glass.on != da.glass.on {
        push_setting(
            &mut out,
            "glass.on",
            Page::Look,
            "Материал окна",
            bool_summary(a.glass.on),
            bool_summary(da.glass.on),
            ChangedReset::Appearance("glass.on"),
        );
    }
    if a.glass.contrast_policy != da.glass.contrast_policy {
        push_setting(
            &mut out,
            "glass.contrast_policy",
            Page::Look,
            "Политика контраста стекла",
            contrast_policy_summary(a.glass.contrast_policy),
            contrast_policy_summary(da.glass.contrast_policy),
            ChangedReset::Appearance("glass.contrast_policy"),
        );
    }
    let design_other_than_radius = a.design.as_ref().is_some_and(|d| {
        if d.surface.is_some() {
            return true;
        }
        d.layout.as_ref().is_some_and(|l| {
            let mut normalized = l.clone();
            normalized.radius = default_layout_radius;
            normalized != crate::design::style::DesignLayout::default()
        })
    });
    if design_other_than_radius && a.design != da.design {
        push_setting(
            &mut out,
            "design",
            Page::Look,
            "Стиль интерфейса",
            design_summary(a.design.as_ref()),
            design_summary(da.design.as_ref()),
            ChangedReset::Appearance("design"),
        );
    }

    if p.off != dp.off {
        push_setting(
            &mut out,
            "off",
            Page::Files,
            "Что показывать в предпросмотре",
            off_summary(&p.off),
            off_summary(&dp.off),
            ChangedReset::Preview("off"),
        );
    }
    preview_bool!(office_system, "Документы через Windows");
    preview_bool!(hints, "Подсказки предпросмотра");
    preview_bool!(props, "Свойства формата");
    preview_bool!(details, "Сведения о файле под предпросмотром");
    preview_bool!(archive_files, "Файлы внутри архивов");
    preview_bool!(player, "Видеоплеер в предпросмотре");
    preview_bool!(look_autoplay, "Быстрый просмотр: автозапуск");
    preview_bool!(look_fit, "Быстрый просмотр: окно по размеру файла");
    if p.max_mb != dp.max_mb {
        push_setting(
            &mut out,
            "max_mb",
            Page::Files,
            "Предельный размер файла для предпросмотра",
            max_mb_summary(p.max_mb),
            max_mb_summary(dp.max_mb),
            ChangedReset::Preview("max_mb"),
        );
    }

    out
}

/// Resets exactly the setting identified by `reset` to its default value.
pub fn reset_changed(
    reset: ChangedReset,
    g: &mut General,
    a: &mut Appearance,
    p: &mut PreviewSettings,
) {
    let dg = General::default();
    let da = Appearance::default().with_defaults(None);
    let dp = PreviewSettings::default();
    match reset {
        ChangedReset::General(key) => match key {
            "search" => g.search.clone_from(&dg.search),
            "language" => g.language.clone_from(&dg.language),
            "copy_path_format" => g.copy_path_format.clone_from(&dg.copy_path_format),
            "folder_target" => g.folder_target.clone_from(&dg.folder_target),
            "motion" => g.motion.clone_from(&dg.motion),
            "terminal" => g.terminal.clone_from(&dg.terminal),
            "editor" => g.editor.clone_from(&dg.editor),
            "icon_pack" => g.icon_pack.clone_from(&dg.icon_pack),
            "disk_queue_max_per_disk" => g.disk_queue_max_per_disk = dg.disk_queue_max_per_disk,
            "fields_open" => g.fields_open = dg.fields_open,
            "show_link_targets" => g.show_link_targets = dg.show_link_targets,
            "show_hidden" => g.show_hidden = dg.show_hidden,
            "show_parent_row" => g.show_parent_row = dg.show_parent_row,
            "sanitize_rename" => g.sanitize_rename = dg.sanitize_rename,
            "size_in_kb" => g.size_in_kb = dg.size_in_kb,
            "show_perf" => g.show_perf = dg.show_perf,
            "keep_in_tray" => g.keep_in_tray = dg.keep_in_tray,
            "catch_explorer" => g.catch_explorer = dg.catch_explorer,
            "own_context_menu" => g.own_context_menu = dg.own_context_menu,
            "menu_ahead" => g.menu_ahead = dg.menu_ahead,
            "fast_recycle" => g.fast_recycle = dg.fast_recycle,
            "disk_queue_enabled" => g.disk_queue_enabled = dg.disk_queue_enabled,
            "auto_update" => g.auto_update = dg.auto_update,
            "show_whats_new" => g.show_whats_new = dg.show_whats_new,
            "clipboard_files" => g.clipboard_files = dg.clipboard_files,
            "mouse_gestures" => g.mouse_gestures = dg.mouse_gestures,
            "list_scrollbar" => g.list_scrollbar = dg.list_scrollbar,
            "middle_autoscroll" => g.middle_autoscroll = dg.middle_autoscroll,
            "smooth_zoom" => g.smooth_zoom = dg.smooth_zoom,
            "keep_log" => g.keep_log = dg.keep_log,
            "smooth_scroll" => g.smooth_scroll = dg.smooth_scroll,
            "folder_sizes" => g.folder_sizes = dg.folder_sizes,
            "show_extensions" => g.show_extensions = dg.show_extensions,
            "cut_names_in_middle" => g.cut_names_in_middle = dg.cut_names_in_middle,
            "empty_hints" => g.empty_hints = dg.empty_hints,
            "show_system" => g.show_system = dg.show_system,
            "localized_names" => g.localized_names = dg.localized_names,
            "adaptive_view" => g.adaptive_view = dg.adaptive_view,
            "wide_preview" => g.wide_preview = dg.wide_preview,
            "wide_dual" => g.wide_dual = dg.wide_dual,
            _ => {}
        },
        ChangedReset::Ui(key) => match key {
            "tab_style" => g.ui.tab_style.clone_from(&dg.ui.tab_style),
            "hidden_drives" => g.ui.hidden_drives.clone_from(&dg.ui.hidden_drives),
            "show_sidebar" => g.ui.show_sidebar = dg.ui.show_sidebar,
            "show_sidebar_tools" => g.ui.show_sidebar_tools = dg.ui.show_sidebar_tools,
            "sidebar_hover" => g.ui.sidebar_hover = dg.ui.sidebar_hover,
            "command_bar" => g.ui.command_bar = dg.ui.command_bar,
            "ops_button" => g.ui.ops_button = dg.ui.ops_button,
            "show_status_bar" => g.ui.show_status_bar = dg.ui.show_status_bar,
            "show_status_git" => g.ui.show_status_git = dg.ui.show_status_git,
            "show_downloads" => g.ui.show_downloads = dg.ui.show_downloads,
            "downloads_tab" => g.ui.downloads_tab = dg.ui.downloads_tab,
            "record_downloads" => g.ui.record_downloads = dg.ui.record_downloads,
            "download_notes" => g.ui.download_notes = dg.ui.download_notes,
            "hover_cards" => g.ui.hover_cards = dg.ui.hover_cards,
            "drag_action_hint" => g.ui.drag_action_hint = dg.ui.drag_action_hint,
            "zebra_rows" => g.ui.zebra_rows = dg.ui.zebra_rows,
            "grid_hide_labels" => g.ui.grid_hide_labels = dg.ui.grid_hide_labels,
            "feat_git" => g.ui.feat_git = dg.ui.feat_git,
            "feat_git_ask" => g.ui.feat_git_ask = dg.ui.feat_git_ask,
            "feat_disk_usage" => g.ui.feat_disk_usage = dg.ui.feat_disk_usage,
            "feat_shelf" => g.ui.feat_shelf = dg.ui.feat_shelf,
            "feat_tags" => g.ui.feat_tags = dg.ui.feat_tags,
            "feat_organizer" => g.ui.feat_organizer = dg.ui.feat_organizer,
            "feat_clouds" => g.ui.feat_clouds = dg.ui.feat_clouds,
            "feat_localsend" => g.ui.feat_localsend = dg.ui.feat_localsend,
            "feat_ftp" => g.ui.feat_ftp = dg.ui.feat_ftp,
            "feat_dupes" => g.ui.feat_dupes = dg.ui.feat_dupes,
            "feat_terminal" => g.ui.feat_terminal = dg.ui.feat_terminal,
            "feat_recycle" => g.ui.feat_recycle = dg.ui.feat_recycle,
            "feat_quicklook" => g.ui.feat_quicklook = dg.ui.feat_quicklook,
            "feat_wsl" => g.ui.feat_wsl = dg.ui.feat_wsl,
            "feat_convert" => g.ui.feat_convert = dg.ui.feat_convert,
            "feat_new_file" => g.ui.feat_new_file = dg.ui.feat_new_file,
            "feat_open_location" => g.ui.feat_open_location = dg.ui.feat_open_location,
            "feat_open_with" => g.ui.feat_open_with = dg.ui.feat_open_with,
            "feat_timeline" => g.ui.feat_timeline = dg.ui.feat_timeline,
            "disk_rings" => g.ui.disk_rings = dg.ui.disk_rings,
            "disk_by_age" => g.ui.disk_by_age = dg.ui.disk_by_age,
            "feat_run_as_admin" => g.ui.feat_run_as_admin = dg.ui.feat_run_as_admin,
            "feat_pin_start" => g.ui.feat_pin_start = dg.ui.feat_pin_start,
            "home_quick_access" => g.ui.home_quick_access = dg.ui.home_quick_access,
            "home_pinned" => g.ui.home_pinned = dg.ui.home_pinned,
            "home_clouds" => g.ui.home_clouds = dg.ui.home_clouds,
            "home_recent" => g.ui.home_recent = dg.ui.home_recent,
            "home_storage" => g.ui.home_storage = dg.ui.home_storage,
            _ => {}
        },
        ChangedReset::Appearance(key) => match key {
            "mode" => a.mode.clone_from(&da.mode),
            "accent" => a.accent.clone_from(&da.accent),
            "dark_preset" => a.dark_preset.clone_from(&da.dark_preset),
            "light_preset" => a.light_preset.clone_from(&da.light_preset),
            "colors" => a.colors.clone_from(&da.colors),
            "radius" => {
                a.radius = da.radius;
                if let Some(d) = a.design.as_mut() {
                    if let Some(layout) = d.layout.as_mut() {
                        layout.radius = crate::design::style::DesignLayout::default().radius;
                        if *layout == crate::design::style::DesignLayout::default() {
                            d.layout = None;
                        }
                    }
                    if d.is_empty() {
                        a.design = None;
                    }
                }
            }
            "ui_font" => a.ui_font.clone_from(&da.ui_font),
            "mono_font" => a.mono_font.clone_from(&da.mono_font),
            "glass.on" => a.glass.on = da.glass.on,
            "glass.contrast_policy" => a.glass.contrast_policy = da.glass.contrast_policy,
            "design" => a.design.clone_from(&da.design),
            _ => {}
        },
        ChangedReset::Preview(key) => match key {
            "off" => p.off.clone_from(&dp.off),
            "office_system" => p.office_system = dp.office_system,
            "hints" => p.hints = dp.hints,
            "props" => p.props = dp.props,
            "details" => p.details = dp.details,
            "archive_files" => p.archive_files = dp.archive_files,
            "player" => p.player = dp.player,
            "look_autoplay" => p.look_autoplay = dp.look_autoplay,
            "look_fit" => p.look_fit = dp.look_fit,
            "max_mb" => p.max_mb = dp.max_mb,
            _ => {}
        },
    }
}

/// A font family row of the font pickers; `None` = the theme's own font.
#[derive(Clone)]
struct FontItem {
    name: Option<SharedString>,
    label: SharedString,
}

impl gpui_kit::component::select::SelectItem for FontItem {
    type Value = Option<SharedString>;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.name
    }

    /// Each family is drawn in its own face.
    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let row = div().child(self.label.clone());
        match &self.name {
            Some(n) => row.font_family(n.clone()),
            None => row,
        }
    }
}

type FontSelect = Entity<gpui_kit::component::select::SelectState<gpui_kit::component::select::SearchableVec<FontItem>>>;

/// The two font pickers of the appearance tab, made at first render.
struct FontPickers {
    ui: FontSelect,
    mono: FontSelect,
    _subs: Vec<Subscription>,
}

pub struct SettingsView {
    /// Settings next to the program, asked once when the page opens.
    portable: crate::settings_file::Portable,
    /// Outcome of the last export, import or move.
    transfer_note: Option<SharedString>,
    /// An import waits for the next start.
    import_ready: bool,
    /// The problem report just made, or why it was not.
    report: Option<Result<std::path::PathBuf, String>>,
    /// A slider of the material has moved since the last save.
    glass_dirty: Rc<std::cell::Cell<bool>>,
    /// Scroll position of the page, one per tab.
    body_scroll: std::collections::HashMap<Page, ScrollHandle>,
    search_scroll: ScrollHandle,
    defaults: General,
    smooth: crate::motion::SmoothScroll,
    /// Interface / monospace font pickers (installed families are listed once).
    fonts: Option<FontPickers>,
    tab: Page,
    /// Editors and terminals found, looked up when their page is opened.
    dev_tools: Option<(Vec<crate::devtools::Tool>, Vec<crate::devtools::Tool>)>,
    plugins_page: Option<Entity<crate::plugins_ui::Page>>,
    /// Command of the code editor.
    editor_input: Entity<InputState>,
    /// The main window, for folders opened from here.
    workspace: WeakEntity<crate::workspace::Workspace>,
    /// External programs looked up when the about tab is opened.
    programs_page: Option<Entity<crate::programs_ui::Page>>,
    index_status: Option<crate::index::Status>,
    index_config: Option<crate::index::Config>,
    /// Drives the index may hold: root and caption.
    index_drives: Vec<(std::path::PathBuf, String)>,
    mft_status: Option<crate::mft_build::MftState>,
    /// FolderFox is the default file manager (None while checking) and the
    /// outcome of the last set/restore.
    default_fm: Option<bool>,
    default_note: Option<SharedString>,
    filter: Entity<InputState>,
    /// A set of panels and modules picked but not applied yet (its index).
    preset_pick: Option<usize>,
    /// The set before the last preset was applied: one click brings it back.
    /// (the set before, the set applied); offered while the applied set holds.
    preset_undo: Option<(UiConfig, UiConfig)>,
    /// Search over all settings (top of the side bar).
    query_input: Entity<InputState>,
    /// Show only settings changed from their defaults.
    only_changed: bool,
    /// While a search runs, `toggle_row` and `settings_card` hand their
    /// matching elements over here instead of drawing them in place.
    found: std::cell::RefCell<Option<Vec<(Page, AnyElement)>>>,
    /// The section being collected for `found`.
    found_tab: std::cell::Cell<Page>,
    /// The lowercased query while collecting.
    found_query: std::cell::RefCell<String>,
    /// Terminal command field of the appearance tab.
    terminal_input: Entity<InputState>,
    /// Optional update mirror / proxy URL input.
    mirror_input: Entity<InputState>,
    /// Path to ffmpeg for conversions (empty = from PATH).
    ffmpeg_input: Entity<InputState>,
    /// Status text of the manual update check button.
    capture: Option<Capture>,
    message: Option<SharedString>,
    /// Colour pickers of the appearance tab by role ("accent", "bg"...),
    /// made at first render; cleared when the colours change elsewhere.
    pickers: std::collections::HashMap<&'static str, (Entity<ColorPickerState>, Subscription)>,
    /// Interface scale being dragged (applied on release: each step would
    /// lay out the whole window again, the slider included).
    scale_pending: Rc<std::cell::Cell<Option<f32>>>,
    /// Name for "Export theme", the result line of the buttons below the
    /// palettes, user languages and the theme/language files rejected.
    theme_name: Entity<InputState>,
    /// Optional author name for publishing a theme to the community catalog.
    theme_author: Entity<InputState>,
    /// Filter over the palette presets on the appearance page.
    theme_filter: Entity<InputState>,
    theme_publish_open: bool,
    theme_publishing: bool,
    theme_publish_pr: Option<String>,
    theme_catalog_open: bool,
    theme_catalog_loading: bool,
    theme_catalog_error: Option<SharedString>,
    theme_catalog: Vec<crate::theme_store::CatalogTheme>,
    theme_installing: Option<String>,
    icon_catalog_open: bool,
    icon_catalog_loading: bool,
    icon_catalog_error: Option<SharedString>,
    icon_catalog: Vec<crate::icon_store::CatalogIconPack>,
    icon_installing: Option<String>,
    theme_sort: crate::likes_store::CatalogSort,
    icon_sort: crate::likes_store::CatalogSort,
    accent_extracting: bool,
    accent_note: Option<SharedString>,
    lang_catalog_open: bool,
    lang_catalog_loading: bool,
    lang_catalog_error: Option<SharedString>,
    lang_catalog: Vec<crate::lang_store::CatalogLanguage>,
    lang_installing: Option<String>,
    installed_lang_codes: std::collections::HashSet<String>,
    look_note: Option<SharedString>,
    i18n_note: Option<SharedString>,
    langs: Vec<(String, String)>,
    scan_errors: Vec<String>,
    /// Icon pack previews rendered in the background, by canonical pack
    /// setting; valid for `pack_preview_gen` of `icon_theme::generation()`.
    pack_preview: std::collections::HashMap<String, Vec<Option<Arc<RenderImage>>>>,
    pack_preview_pending: std::collections::HashSet<String>,
    pack_preview_gen: u64,
    /// Folder packs in the config themes folder, cached while the dialog is
    /// open and refreshed on open and on "Обновить список".
    icon_packs: Vec<String>,
    /// Cached `layouts.json` date grouping switch; updated when toggled.
    layouts_auto_group: bool,
    /// The pack button under the mouse (its preview is shown instead of the selected one's).
    pack_hover: Option<String>,
    /// Redraws the index status while a build runs.
    _index_poll: Option<Task<()>>,
    save_error_rev: u64,
    _subs: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(workspace: WeakEntity<crate::workspace::Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Найти команду")));
        let terminal_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(tr("Терминал (пусто — автоматически)"));
            let command = General::get(cx).terminal;
            if !command.starts_with("preset:") {
                st.set_value(command, window, cx);
            }
            st
        });
        let editor_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(tr("Команда редактора (пусто — нет пункта в меню)"));
            st.set_value(General::get(cx).editor, window, cx);
            st
        });
        let mirror_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(tr("Зеркало / прокси URL (необязательно)"));
            st.set_value(General::get(cx).update_mirror, window, cx);
            st
        });
        let ffmpeg_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(tr("Путь к ffmpeg (пусто — найти в PATH)"));
            st.set_value(General::get(cx).convert.ffmpeg, window, cx);
            st
        });
        let query_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Поиск настроек…")));
        let theme_filter = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Поиск темы…")));
        let view = cx.entity().downgrade();
        let signals = crate::signals::entity(cx);
        let init_save_error_rev = signals.read(cx).save_error_rev;
        let subs = vec![
            cx.observe(&signals, |this, signals, cx| {
                let rev = signals.read(cx).save_error_rev;
                if rev != this.save_error_rev {
                    this.save_error_rev = rev;
                    cx.notify();
                }
            }),
            cx.subscribe(&query_input, |this, _, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    this.search_scroll.set_offset(Default::default());
                    cx.notify();
                }
            }),
            cx.subscribe(&theme_filter, |_, _, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    cx.notify();
                }
            }),
            cx.subscribe(&ffmpeg_input, |_, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    let mut general = General::get(cx);
                    if general.convert.ffmpeg != text {
                        general.convert.ffmpeg = text;
                        set_general(general, cx);
                    }
                }
            }),
            cx.subscribe(&editor_input, |_, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    let general = General::get(cx);
                    if general.editor != text {
                        set_general(General { editor: text, ..general }, cx);
                    }
                }
            }),
            cx.subscribe(&terminal_input, |this, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    let general = General::get(cx);
                    if general.terminal != text {
                        set_general(General { terminal: text, ..general }, cx);
                    }
                    let _ = this;
                }
            }),
            cx.subscribe(&mirror_input, |this, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    let general = General::get(cx);
                    if general.update_mirror != text {
                        set_general(General { update_mirror: text, ..general }, cx);
                    }
                    let _ = this;
                }
            }),

            cx.observe_global_in::<General>(window, |this, window, cx| {
                this.query_input.update(cx, |f, cx| f.set_placeholder(tr("Поиск настроек…"), window, cx));
                this.theme_filter.update(cx, |f, cx| f.set_placeholder(tr("Поиск темы…"), window, cx));
                this.filter.update(cx, |f, cx| f.set_placeholder(tr("Найти команду"), window, cx));
            }),
            cx.subscribe(&filter, |_, _, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    cx.notify();
                }
            }),
            // While recording, take every keystroke before any key binding
            // sees it, so even Tab, Esc or keys already in use can be assigned.
            // Esc clears the search before closing the settings view.
            cx.intercept_keystrokes({
                let ws = workspace.clone();
                let owner = window.window_handle().window_id();
                let search = query_input.clone();
                move |ev, window, cx| {
                    if window.window_handle().window_id() != owner
                        || gpui_kit::component::WindowExt::has_active_dialog(window, cx)
                    {
                        return;
                    }
                    let recording = view.read_with(cx, |v, _| v.capture.is_some()).unwrap_or(false);
                    if !recording {
                        if ev.keystroke.modifiers == Modifiers::control() && ev.keystroke.key == "f" {
                            cx.stop_propagation();
                            search.focus_handle(cx).focus(window, cx);
                        } else if ev.keystroke.key == "escape" && !ev.keystroke.modifiers.modified() {
                            cx.stop_propagation();
                            if search.read(cx).value().is_empty() {
                                let _ = ws.update(cx, |ws, cx| ws.close_settings(window, cx));
                            } else {
                                search.update(cx, |input, cx| input.set_value("", window, cx));
                            }
                        }
                        return;
                    }
                    if ev.keystroke.is_modifier_key() {
                        return;
                    }
                    cx.stop_propagation();
                    let keystroke = ev.keystroke.clone();
                    let _ = view.update(cx, |v, cx| v.on_captured(keystroke, cx));
                }
            }),
            // Leaving the window cancels key capture instead of leaving it armed.
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() && this.capture.take().is_some() {
                    cx.notify();
                }
            }),
        ];
        // User themes and languages are re-read whenever the settings open.
        let mut scan_errors = crate::themes::scan_user();
        let (langs, lang_errors) = crate::i18n::user_languages();
        scan_errors.extend(lang_errors);
        let icon_packs = crate::icon_theme::list_packs();
        let layouts_auto_group = crate::util::config_dir()
            .map(|d| {
                crate::util::load_json_resilient::<folderfox_core::layouts::LayoutStore>(&d.join("layouts.json"))
                    .auto_group_downloads
            })
            .unwrap_or(true);
        let theme_name = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название темы")));
        let theme_author = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Автор (необязательно)")));
        // xdg-mime / reg take a moment: ask in the background.
        cx.spawn(async move |this, cx| {
            let is = cx.background_spawn(async { crate::defaultfm::is_default() }).await;
            let _ = this.update(cx, |this, cx| {
                this.default_fm = Some(is);
                cx.notify();
            });
        })
        .detach();
        // Refresh index snapshot off the UI thread so render stays allocation/disk-free.
        cx.spawn(async move |this, cx| {
            let (st, cfg, mft, drives) = cx
                .background_spawn(async {
                    (crate::index::status(), crate::index::config(), crate::mft_build::state(), crate::index::drives())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.index_status = Some(st);
                this.index_config = Some(cfg);
                this.mft_status = Some(mft);
                this.index_drives = drives;
                cx.notify();
            });
        })
        .detach();
        // Which language files exist on disk, read off the UI thread.
        cx.spawn(async move |this, cx| {
            let codes: std::collections::HashSet<String> = cx
                .background_spawn(async {
                    crate::i18n::dir()
                        .and_then(|d| std::fs::read_dir(d).ok())
                        .map(|rd| {
                            rd.flatten()
                                .filter_map(|e| {
                                    let p = e.path();
                                    if p.file_name()
                                        .and_then(|n| n.to_str())
                                        .is_none_or(|n| n.starts_with('.'))
                                    {
                                        return None;
                                    }
                                    if p.extension().is_some_and(|x| x == "json") {
                                        p.file_stem().and_then(|s| s.to_str()).map(str::to_string)
                                    } else {
                                        None
                                    }
                                })
                                .collect::<std::collections::HashSet<String>>()
                        })
                        .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.installed_lang_codes = codes;
                cx.notify();
            });
        })
        .detach();
        Self {
            tab: Page::General,
            dev_tools: None,
            plugins_page: None,
            editor_input,
            workspace,
            programs_page: None,
            index_status: None,
            index_config: None,
            index_drives: Vec::new(),
            mft_status: None,
            default_fm: None,
            default_note: None,
            filter,
            preset_pick: None,
            preset_undo: None,
            query_input,
            only_changed: false,
            search_scroll: Default::default(),
            defaults: General::default(),
            found: Default::default(),
            found_tab: std::cell::Cell::new(Page::General),
            found_query: Default::default(),
            terminal_input,
            mirror_input,
            ffmpeg_input,
            capture: None,
            message: None,
            pickers: Default::default(),
            scale_pending: Default::default(),
            glass_dirty: Default::default(),
            portable: crate::settings_file::portable(),
            transfer_note: None,
            import_ready: false,
            report: None,
            body_scroll: Default::default(),
            smooth: Default::default(),
            theme_name,
            theme_author,
            theme_filter,
            theme_publish_open: false,
            theme_publishing: false,
            theme_publish_pr: None,
            theme_catalog_open: false,
            theme_catalog_loading: false,
            theme_catalog_error: None,
            theme_catalog: Vec::new(),
            theme_installing: None,
            icon_catalog_open: false,
            icon_catalog_loading: false,
            icon_catalog_error: None,
            icon_catalog: Vec::new(),
            icon_installing: None,
            theme_sort: CatalogSort::default(),
            icon_sort: CatalogSort::default(),
            accent_extracting: false,
            accent_note: None,
            lang_catalog_open: false,
            lang_catalog_loading: false,
            lang_catalog_error: None,
            lang_catalog: Vec::new(),
            lang_installing: None,
            installed_lang_codes: Default::default(),
            look_note: None,
            i18n_note: None,
            langs,
            scan_errors,
            pack_preview: Default::default(),
            pack_preview_pending: Default::default(),
            pack_preview_gen: 0,
            icon_packs,
            layouts_auto_group,
            pack_hover: None,
            fonts: None,
            _index_poll: None,
            save_error_rev: init_save_error_rev,
            _subs: subs,
        }
    }

    /// Starts rendering the preview of icon pack `value` unless it is cached
    /// or on its way; the work happens off the UI thread.
    fn ensure_pack_preview(&mut self, value: &str, cx: &mut Context<Self>) {
        let generation = crate::icon_theme::generation();
        if self.pack_preview_gen != generation {
            self.pack_preview_gen = generation;
            self.pack_preview.clear();
            self.pack_preview_pending.clear();
        }
        if self.pack_preview.contains_key(value) || !self.pack_preview_pending.insert(value.to_string()) {
            return;
        }
        let key = value.to_string();
        cx.spawn(async move |this, cx| {
            let setting = key.clone();
            let images = cx
                .background_spawn(async move { crate::icon_theme::preview_images(&setting, PACK_PREVIEW_PX) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.pack_preview_gen == generation {
                    this.pack_preview_pending.remove(&key);
                    this.pack_preview.insert(key, images);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn start_capture(&mut self, id: &'static str, index: Option<usize>, cx: &mut Context<Self>) {
        self.capture = Some(Capture { id, index });
        self.message = None;
        cx.notify();
    }

    fn on_captured(&mut self, ks: Keystroke, cx: &mut Context<Self>) {
        let Some(capture) = self.capture.take() else { return };
        let plain = !ks.modifiers.modified();
        if plain && ks.key == "escape" {
            cx.notify();
            return;
        }
        let Some(key) = keymap::keystroke_string(&ks) else { return };
        let mut keys = keymap::keys(capture.id, cx);
        match capture.index {
            Some(i) if i < keys.len() => keys[i] = key.clone(),
            _ => keys.push(key.clone()),
        }
        let mut seen = std::collections::HashSet::new();
        keys.retain(|k| seen.insert(k.clone()));
        let taken = keymap::set(capture.id, keys, cx);
        self.message = (!taken.is_empty()).then(|| {
            trf("{} больше не делает: {}", &[&keymap::display(&key), &taken.join(", ")]).into()
        });
        cx.notify();
    }

    fn remove_key(&mut self, id: &'static str, index: usize, cx: &mut Context<Self>) {
        let mut keys = keymap::keys(id, cx);
        if index < keys.len() {
            keys.remove(index);
            keymap::set(id, keys, cx);
        }
        self.capture = None;
        cx.notify();
    }
}

/// Section names by tab, as in the side bar.
impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let danger = theme.danger;
        let (bg, sidebar_bg, border, accent, fg, muted, primary) = (
            crate::glass::canvas(cx),
            crate::glass::panel(cx),
            theme.border,
            theme.accent,
            theme.foreground,
            theme.muted_foreground,
            theme.primary,
        );

        let room = f32::from(window.viewport_size().width) / crate::ui::scale();
        let compact = room < 700.;
        let query_input = self.query_input.clone();
        let search = || Input::new(&query_input).small().cleanable(true);
        let changed_count = collect_changed_settings(
            &General::get(cx),
            &cx.try_global::<Appearance>()
                .cloned()
                .unwrap_or_else(|| Appearance::default().with_defaults(None)),
            &PreviewSettings::get(cx),
        )
        .len();
        let mut nav = v_flex()
            .w(crate::ui::s(if compact { 56. } else { 240. }))
            .h_full()
            .flex_shrink_0()
            .bg(sidebar_bg)
            .border_r_1()
            .border_color(border)
            .map(|d| if compact { d.p_2() } else { d.p_3() })
            .gap_1()
            .child(
                h_flex()
                    .pb_3()
                    .mb_1()
                    .border_b_1()
                    .border_color(border)
                    .justify_between()
                    .items_center()
                    .child(
                        Button::new("settings-back")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .when(!compact, |b| b.label(tr("Назад к файлам")))
                            .when(compact, |b| b.named_tooltip(tr("Назад к файлам")))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let _ = this.workspace.update(cx, |ws, cx| ws.close_settings(window, cx));
                            })),
                    ),
            )
            .when(!compact, |nav| nav.child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(tr("Настройки")),
            )
            .child(
                v_flex()
                    .gap_2()
                    .pb_2()
                    .child(search())
                    .when(!compact, |d| {
                        d.child(
                            Button::new("settings-changed-toggle")
                                .small()
                                .ghost()
                                .icon(Lucide::SlidersHorizontal)
                                .label(trf("Изменённые ({})", &[&changed_count]))
                                .selected(self.only_changed && changed_count > 0)
                                .disabled(changed_count == 0 && !self.only_changed)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.query_input.update(cx, |i, cx| i.set_value("", window, cx));
                                    this.only_changed = !this.only_changed;
                                    this.search_scroll.set_offset(Default::default());
                                    cx.notify();
                                })),
                        )
                    }),
            ));

        let searching = !self.query_input.read(cx).value().trim().is_empty();
        let mut nav_list = v_flex()
            .id("settings-nav-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1();
        for page in Page::ALL {
            let active = self.tab == page && !searching && !self.only_changed;
            let icon = page.icon().size_4().text_color(if self.tab == page { primary } else { muted });
            nav_list = nav_list.child(
                h_flex()
                    .id(("set-nav", page as usize))
                    .aria_label(tr(page.title()))
                    .flex_shrink_0()
                    .px_2p5()
                    .py_1p5()
                    .gap_2p5()
                    .rounded_md()
                    .items_center()
                    .cursor_pointer()
                    .bg(if active { accent } else { transparent_black() })
                    .hover(move |s| s.bg(accent))
                    .text_sm()
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { fg } else { muted })
                    .child(icon)
                    .when(!compact, |d| d.child(div().truncate().child(tr(page.title()))))
                    .when(compact, |d| d.justify_center().tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tr(page.title())).build(window, cx)
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.query_input.update(cx, |i, cx| i.set_value("", window, cx));
                        this.only_changed = false;
                        this.open_page(page, cx);
                    })),
            );
        }
        nav = nav.child(nav_list);

        let show_changed = self.only_changed && !searching;
        let scroll = if searching || show_changed {
            self.search_scroll.clone()
        } else {
            self.body_scroll.entry(self.tab).or_default().clone()
        };
        let query = self.query_input.read(cx).value().trim().to_lowercase();
        let (page_title, content): (&'static str, AnyElement) = if searching {
            (tr("Поиск по настройкам"), self.render_search_results(&query, window, cx))
        } else if show_changed {
            (tr("Изменённые настройки"), self.render_changed_settings(window, cx))
        } else {
            (tr(self.tab.title()), self.render_page(self.tab, window, cx))
        };

        let view = cx.entity().downgrade();
        h_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            // A click anywhere first takes the focus out of the text fields;
            // a click into a field focuses it again right after. Clicking away
            // from a capture chip also cancels key capture.
            .capture_any_mouse_down(move |_, window, cx| {
                window.blur(cx);
                let _ = view.update(cx, |this, cx| {
                    if this.capture.take().is_some() {
                        cx.notify();
                    }
                });
            })
            .child(nav)
            .child(
                div().relative().flex_1().min_w_0().h_full().child(self.smooth.layer(&scroll)).child(crate::motion::fade(
                ("settings-page", self.tab as usize),
                div()
                    .id(("settings-body-scroll", self.tab as usize))
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .map(|d| if room < 900. { d.p_3() } else { d.px_8().py_6() })
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(crate::ui::s(860.))
                            .gap_4()
                            .when(compact, |d| {
                                let toggle = Button::new("settings-changed-compact")
                                    .small()
                                    .ghost()
                                    .icon(Lucide::SlidersHorizontal)
                                    .label(trf("Изменённые ({})", &[&changed_count]))
                                    .selected(self.only_changed && changed_count > 0)
                                    .disabled(changed_count == 0 && !self.only_changed)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.query_input.update(cx, |i, cx| i.set_value("", window, cx));
                                        this.only_changed = !this.only_changed;
                                        this.search_scroll.set_offset(Default::default());
                                        cx.notify();
                                    }));
                                d.child(h_flex().gap_2().items_center().child(div().flex_1().min_w_0().child(search())).child(toggle))
                            })
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .pb_2()
                                    .border_b_1()
                                    .border_color(border)
                                    .child(div().flex_1().min_w_0().text_xl().font_weight(FontWeight::SEMIBOLD).child(page_title))
                                    .child(
                                        crate::ui::icon_close_btn("settings-close-top", tr("Закрыть настройки (Esc)"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                let _ = this.workspace.update(cx, |ws, cx| ws.close_settings(window, cx));
                                            })),
                                    ),
                            )
                            .when_some(schema::save_error(), |d, e| {
                                let text = trf("Настройки не сохранены: {}", &[&crate::i18n::say(&e)]);
                                d.child(div().text_sm().text_color(danger).child(text))
                            })
                            .child(content),
                    ),
                )),
            )
            .into_any_element()
    }
}

impl SettingsView {
    fn render_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match page {
            Page::General => {
                let general = General::get(cx);
                let formats = [
                    ("raw", "Как есть"),
                    ("quoted", "В кавычках"),
                    ("forward_slash", "Прямые слэши (/)"),
                ].into_iter().map(|(key, label)| {
                    let next = General { copy_path_format: key.into(), ..general.clone() };
                    (tr(label).into(), general.copy_path_format == key, next)
                }).collect();
                let files = v_flex()
                    .child(h_flex().gap_2()
                        .child(div().flex_1().min_w_0().child(self.choice(
                            "copy-path-format", "Формат копирования пути", "", formats, cx,
                        )))
                        .when(general.copy_path_format != self.defaults.copy_path_format, |d| {
                            d.child(self.reset_btn("copy-path-format", |g, defaults| {
                                g.copy_path_format.clone_from(&defaults.copy_path_format);
                            }, cx))
                        }))
                    .child(self.switch(
                        "size-in-kb",
                        "Показывать все размеры в КБ",
                        "Как в Проводнике Windows (колонка «Размер»)",
                        |g| &mut g.size_in_kb,
                        cx,
                    ));
                let rename = v_flex().child(self.switch(
                    "sanitize-rename",
                    "Автоочистка запрещённых символов при переименовании",
                    ": → « - », /\\| → «-», \" → «'», *?<> удаляются. Пробелы и точки в конце убираются.",
                    |g| &mut g.sanitize_rename,
                    cx,
                ));
                self.render_general_section(cx)
                    .child(self.render_language_catalog_card(cx))
                    .child(self.settings_card("Файлы", files, cx))
                    .child(self.settings_card("Переименование", rename, cx))
                    .into_any_element()
            }
            Page::Workspace => v_flex()
                .gap_4()
                .child(self.render_interface_section(cx))
                .child(self.render_hidden_drives_section(cx))
                .child(self.render_menu_section(cx))
                .into_any_element(),
            Page::Look => self.render_appearance(window, cx).into_any_element(),
            Page::Files => v_flex()
                .gap_4()
                .child(self.render_preview(cx))
                .child(self.render_archives_section(cx))
                .child(self.render_search_section(cx))
                .into_any_element(),
            Page::Extensions => v_flex()
                .gap_4()
                .child(self.render_plugins_section(cx))
                .child(self.render_programs_section(cx))
                .child(self.render_developer_section(cx))
                .into_any_element(),
            Page::Keys => self.render_keys(cx).into_any_element(),
            Page::System => self.render_system_section(cx).into_any_element(),
            Page::About => v_flex()
                .gap_4()
                .child(crate::about::header(cx))
                .child(self.settings_card("Обновления", crate::updater_ui::controls(cx), cx))
                .child(self.settings_card("Сообщить о проблеме", self.render_report(cx), cx))
                .child(crate::about::render(cx))
                .into_any_element(),
        }
    }

    #[cfg(debug_assertions)]
    pub fn show_tab(&mut self, tab: usize, scrolled: f32, cx: &mut Context<Self>) {
        let tab = Page::ALL[tab.min(Page::ALL.len() - 1)];
        self.open_page(tab, cx);
        self.body_scroll.entry(tab).or_default().set_offset(point(px(0.), px(-scrolled)));
    }

    /// The colour picker of `role` ("accent" or a `themes::ROLES` key),
    /// made with `value` the first time.
    fn picker(&mut self, role: &'static str, value: Hsla, window: &mut Window, cx: &mut Context<Self>) -> Entity<ColorPickerState> {
        if let Some((state, _)) = self.pickers.get(role) {
            return state.clone();
        }
        let state = cx.new(|cx| ColorPickerState::new(window, cx).default_value(value));
        let sub = cx.subscribe_in(&state, window, move |_, _, ev: &ColorPickerEvent, window, cx| {
            let ColorPickerEvent::Change(Some(c)) = ev else { return };
            let mut a = cx.try_global::<Appearance>().cloned().unwrap_or_default();
            let hex = crate::themes::hex(*c);
            if role == "glass" {
                a.glass.tint = hex;
            } else if role == "accent" {
                a.accent = Some(hex);
            } else {
                let mode = if cx.theme().mode.is_dark() { "dark" } else { "light" };
                a.colors.insert(format!("{mode}.{role}"), hex);
            }
            apply_appearance(a, Some(window), cx);
        });
        self.pickers.insert(role, (state.clone(), sub));
        state
    }

    /// Makes the font pickers on first use; the installed families are read once.
    fn ensure_fonts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::select::{SearchableVec, SelectEvent, SelectState};
        if self.fonts.is_some() {
            return;
        }
        let current = cx.try_global::<Appearance>().cloned().unwrap_or_default();
        let mut items = vec![FontItem { name: None, label: tr("Как в теме").into() }];
        items.extend(cx.text_system().all_font_names().into_iter().filter(|n| !n.is_empty()).map(|n| FontItem {
            name: Some(n.clone().into()),
            label: n.into(),
        }));
        let mut subs = Vec::new();
        let mut make = |own: &Option<String>, mono: bool, window: &mut Window, cx: &mut Context<Self>| {
            let row = own.as_ref().and_then(|f| items.iter().position(|i| i.name.as_deref() == Some(f.as_str()))).unwrap_or(0);
            let list = items.clone();
            let state = cx.new(|cx| {
                SelectState::new(SearchableVec::new(list), Some(gpui_kit::component::IndexPath::default().row(row)), window, cx)
                    .searchable(true)
            });
            subs.push(cx.subscribe_in(&state, window, move |_, _, ev: &SelectEvent<SearchableVec<FontItem>>, window, cx| {
                let SelectEvent::Confirm(v) = ev;
                let name = v.clone().flatten().map(|n| n.to_string());
                let mut a = cx.try_global::<Appearance>().cloned().unwrap_or_default();
                if mono {
                    a.mono_font = name;
                } else {
                    a.ui_font = name;
                }
                apply_appearance(a, Some(window), cx);
            }));
            state
        };
        let ui = make(&current.ui_font, false, window, cx);
        let mono = make(&current.mono_font, true, window, cx);
        self.fonts = Some(FontPickers { ui, mono, _subs: subs });
    }

    /// Status and buttons for "default file manager".
    fn render_default_fm(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let status = match self.default_fm {
            None => tr("проверяю…"),
            Some(true) => tr("Папки открываются в FolderFox."),
            Some(false) => tr("Папки открываются другой программой."),
        };
        let act = |restore: bool| {
            cx.listener(move |this: &mut Self, _, _, cx| {
                this.default_note = Some(tr("подождите…").into());
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let (result, is) = cx
                        .background_spawn(async move {
                            let r = if restore { crate::defaultfm::restore() } else { crate::defaultfm::set() };
                            (r, crate::defaultfm::is_default())
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.default_fm = Some(is);
                        this.default_note = Some(match result {
                            Ok(()) if restore => tr("Прежняя программа возвращена.").into(),
                            Ok(()) => tr("Готово: папки будут открываться в FolderFox.").into(),
                            Err(e) => trf("Не получилось: {}", &[&crate::i18n::say(&e)]).into(),
                        });
                        cx.notify();
                    });
                })
                .detach();
            })
        };
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().text_xs().text_color(muted).child(status))
                    .child(
                        Button::new("default-fm-set")
                            .small()
                            .label(tr("Сделать по умолчанию"))
                            .disabled(self.default_fm == Some(true))
                            .on_click(act(false)),
                    )
                    .child(Button::new("default-fm-restore").small().label(tr("Вернуть как было")).on_click(act(true))),
            )
            .children(self.default_note.clone().map(|n| div().text_xs().text_color(muted).child(n)))
            .child(div().text_xs().text_color(muted).child(if cfg!(windows) {
                tr("Только для вашей учётной записи; Win+E по-прежнему открывает Проводник.")
            } else {
                tr("Через xdg-mime (inode/directory); браузеры и другие программы откроют папки в FolderFox.")
            }))
    }

    /// Opens (creating it) a user-files folder in a new tab of FolderFox itself
    /// (not through the system: that may be FolderFox again, as a second
    /// window) and closes the settings; errors go to the note.
    fn open_folder(&mut self, dir: Option<std::path::PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let result = dir.ok_or_else(|| "no config dir".to_string()).and_then(|d| {
            std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
            Ok(d)
        });
        match result {
            Ok(d) => {
                let opened = self.workspace.update(cx, |ws, cx| {
                    ws.close_settings(window, cx);
                    ws.open_tab(d, window, cx);
                });
                if opened.is_ok() {
                    return;
                }
            }
            Err(e) => self.look_note = Some(trf("Не удалось открыть: {}", &[&crate::i18n::say(&e)]).into()),
        }
        cx.notify();
    }

    /// Fetches aggregate likes and the local liked-ID set off the UI thread.
    /// Fetches remote like counts AND loads local liked IDs independently into
    /// the process-wide `LikesState` global so heart buttons unlock as soon as
    /// the fast local file finishes, and slow GET responses never clobber newer
    /// confirmed POST results. Network errors are silent for offline use.
    fn refresh_likes(&mut self, cx: &mut Context<Self>) {
        if !cx.has_global::<crate::likes_store::LikesState>() {
            cx.set_global(crate::likes_store::LikesState::default());
        }
        let (need_local, remote_start_gen) = cx.update_global::<
            crate::likes_store::LikesState,
            (bool, Option<u64>),
        >(|state, _| {
            let need_local = if !state.local_loaded && !state.local_loading {
                state.local_loading = true;
                true
            } else {
                false
            };
            let remote_gen = if !state.remote_loading {
                state.remote_loading = true;
                Some(state.mutation_gen)
            } else {
                None
            };
            (need_local, remote_gen)
        });
        if need_local {
            cx.spawn(async move |_, cx| {
                let local = cx
                    .background_spawn(async { crate::likes_store::load_local_likes() })
                    .await;
                let _ = cx.update(|cx| {
                    cx.update_global::<crate::likes_store::LikesState, _>(|state, _| {
                        state.local_loading = false;
                        if !state.local_loaded {
                            state.local = local;
                            state.local_loaded = true;
                        }
                    });
                    cx.refresh_windows();
                });
            })
            .detach();
        }
        if let Some(start_gen) = remote_start_gen {
            cx.spawn(async move |_, cx| {
                let remote = cx
                    .background_spawn(async { crate::likes_store::fetch_likes() })
                    .await;
                let _ = cx.update(|cx| {
                    cx.update_global::<crate::likes_store::LikesState, _>(|state, _| {
                        match remote {
                            Ok(counts) => state.apply_remote_snapshot(counts, start_gen),
                            Err(_) => {
                                state.remote_loading = false;
                            }
                        }
                    });
                    cx.refresh_windows();
                });
            })
            .detach();
        }
    }

    /// Sends one like/unlike request off the UI thread using the shared
    /// `LikesState` global lock so two windows can never send duplicate `+1`.
    fn toggle_like(&mut self, kind: LikeKind, id: String, cx: &mut Context<Self>) {
        if !cx.has_global::<crate::likes_store::LikesState>() {
            return;
        }
        let key = (kind, id.clone());
        let like = cx.update_global::<crate::likes_store::LikesState, Option<bool>>(|state, _| {
            if !state.local_loaded || state.busy.contains(&key) {
                return None;
            }
            let was_liked = state.local.contains(kind, &id);
            state.busy.insert(key.clone());
            Some(!was_liked)
        });
        let Some(like) = like else {
            return;
        };
        cx.refresh_windows();
        cx.spawn(async move |this, cx| {
            let remote_id = id.clone();
            let res = cx
                .background_spawn(async move {
                    let count = crate::likes_store::toggle_like_remote(kind, &remote_id, like)?;
                    let save_res = crate::likes_store::update_local_like(kind, &remote_id, like);
                    Ok::<(u64, Result<crate::likes_store::LocalLikes, String>), String>((
                        count, save_res,
                    ))
                })
                .await;
            let _ = cx.update(|cx| {
                let mut note_err: Option<String> = None;
                cx.update_global::<crate::likes_store::LikesState, _>(|state, _| {
                    state.busy.remove(&key);
                    match res {
                        Ok((count, save_res)) => {
                            // Always keep confirmed state in shared process memory even if
                            // persisting `catalog-likes.json` fails.
                            state.record_confirmed(kind, &id, like, count);
                            match save_res {
                                Ok(disk_local) => state.merge_disk_local(disk_local),
                                Err(e) => note_err = Some(e),
                            }
                        }
                        Err(e) => note_err = Some(e),
                    }
                });
                if let Some(e) = note_err {
                    let msg: SharedString = crate::i18n::say(&e).into();
                    let _ = this.update(cx, |this, cx| {
                        match kind {
                            LikeKind::Theme => this.theme_catalog_error = Some(msg),
                            LikeKind::Icon => this.icon_catalog_error = Some(msg),
                        }
                        cx.notify();
                    });
                }
                cx.refresh_windows();
            });
        })
        .detach();
    }

    fn like_button(&self, kind: LikeKind, id: &str, cx: &mut Context<Self>) -> Button {
        let (local_loaded, liked, busy, count) = cx
            .try_global::<crate::likes_store::LikesState>()
            .map_or((false, false, false, 0), |s| {
                (
                    s.local_loaded,
                    s.local.contains(kind, id),
                    s.busy.contains(&(kind, id.to_string())),
                    if s.remote_loaded || s.confirmed_at.contains_key(&(kind, id.to_string())) {
                        s.counts.get(kind, id)
                    } else {
                        0
                    },
                )
            });
        let color = if liked {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        };
        let tip = if liked { tr("Убрать лайк") } else { tr("Нравится") };
        let id_owned = id.to_string();
        let mut button = Button::new(ElementId::Name(format!("like-{}-{id}", kind.as_str()).into()))
            .xsmall()
            .ghost()
            .icon(Lucide::Heart)
            .disabled(!local_loaded || busy)
            .text_color(color)
            .named_tooltip(tip)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_like(kind, id_owned.clone(), cx);
            }));
        if count > 0 {
            button = button.label(count.to_string());
        }
        button
    }

    fn catalog_sort_row(theme_catalog: bool, current: CatalogSort, cx: &mut Context<Self>) -> Div {
        let mut row = h_flex().gap_1().items_center();
        for (i, (sort, label)) in [
            (CatalogSort::Popular, tr("Популярные")),
            (CatalogSort::Newest, tr("Новые")),
            (CatalogSort::Name, tr("По имени")),
        ]
        .into_iter()
        .enumerate()
        {
            let id = if theme_catalog { "theme-sort" } else { "icon-sort" };
            row = row.child(
                Button::new((id, i))
                    .xsmall()
                    .ghost()
                    .label(label)
                    .selected(current == sort)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if theme_catalog {
                            this.theme_sort = sort;
                        } else {
                            this.icon_sort = sort;
                        }
                        cx.notify();
                    })),
            );
        }
        row
    }

    fn extract_accent_from_wallpaper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.accent_extracting {
            return;
        }
        let current = cx.try_global::<Appearance>().cloned().unwrap_or_default();
        let custom_path = current.glass.wallpaper_path.as_deref().map(std::path::PathBuf::from);
        let dark = cx.theme().mode.is_dark();
        self.accent_extracting = true;
        self.accent_note = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    crate::wallpaper::extract_accent_from_wallpaper(custom_path.as_deref(), dark)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.accent_extracting = false;
                match res {
                    Ok(rgb) => {
                        let hex = format!("{rgb:06x}");
                        let mut next = cx.try_global::<Appearance>().cloned().unwrap_or_default();
                        next.accent = Some(hex);
                        this.pickers.clear();
                        this.accent_note = None;
                        apply_appearance(next, Some(window), cx);
                    }
                    Err(e) => {
                        this.accent_note = Some(
                            trf("Не удалось подобрать акцент: {}", &[&crate::i18n::say(&e)])
                                .into(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_theme_catalog(&mut self, cx: &mut Context<Self>) {
        if self.theme_catalog_loading {
            return;
        }
        if self.theme_catalog.is_empty()
            && let Some(cached) = crate::theme_store::load_cached()
        {
            self.theme_catalog = cached;
        }
        self.theme_catalog_loading = true;
        self.theme_catalog_error = None;
        if crate::theme_store::is_official_catalog() {
            self.refresh_likes(cx);
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx.background_spawn(async { crate::theme_store::fetch_catalog() }).await;
            let _ = this.update(cx, |this, cx| {
                this.theme_catalog_loading = false;
                match res {
                    Ok(list) => this.theme_catalog = list,
                    Err(e) => this.theme_catalog_error = Some(crate::i18n::say(&e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install_catalog_theme(
        &mut self,
        entry: crate::theme_store::CatalogTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.theme_installing.is_some() {
            return;
        }
        self.theme_installing = Some(entry.id.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx.background_spawn(async move { crate::theme_store::install_theme(&entry) }).await;
            let _ = this.update_in(cx, |this, _window, cx| {
                this.theme_installing = None;
                match res {
                    Ok(saved) => {
                        this.look_note = Some(trf("Тема «{}» установлена", &[&saved.name]).into());
                    }
                    Err(e) => {
                        this.look_note = Some(trf("Не удалось установить тему: {}", &[&crate::i18n::say(&e)]).into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_icon_catalog(&mut self, cx: &mut Context<Self>) {
        if self.icon_catalog_loading {
            return;
        }
        let load_cache = self.icon_catalog.is_empty();
        self.icon_catalog_loading = true;
        self.icon_catalog_error = None;
        if crate::icon_store::is_official_catalog() {
            self.refresh_likes(cx);
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            if load_cache {
                let cached =
                    cx.background_spawn(async { crate::icon_store::load_cached() }).await;
                if let Some(list) = cached {
                    let _ = this.update(cx, |this, cx| {
                        if this.icon_catalog.is_empty() {
                            this.icon_catalog = list;
                        }
                        cx.notify();
                    });
                }
            }
            let res = cx.background_spawn(async { crate::icon_store::fetch_catalog() }).await;
            let _ = this.update(cx, |this, cx| {
                this.icon_catalog_loading = false;
                match res {
                    Ok(list) => this.icon_catalog = list,
                    Err(e) => this.icon_catalog_error = Some(crate::i18n::say(&e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install_catalog_icon_pack(
        &mut self,
        entry: crate::icon_store::CatalogIconPack,
        cx: &mut Context<Self>,
    ) {
        if self.icon_installing.is_some() {
            return;
        }
        self.icon_installing = Some(entry.id.clone());
        self.icon_catalog_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    crate::icon_store::install_pack(&entry).map(|pack_name| {
                        let packs = crate::icon_theme::list_packs();
                        (pack_name, packs)
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.icon_installing = None;
                match res {
                    Ok((pack_name, packs)) => {
                        this.icon_packs = packs;
                        let mut g = General::get(cx);
                        g.icon_pack = pack_name;
                        set_general(g, cx);
                        crate::icons::IconCache::global(cx).update(cx, |c, cx| {
                            c.clear_cache(cx);
                            cx.notify();
                        });
                        cx.refresh_windows();
                    }
                    Err(e) => this.icon_catalog_error = Some(crate::i18n::say(&e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_lang_catalog(&mut self, cx: &mut Context<Self>) {
        if self.lang_catalog_loading {
            return;
        }
        let load_cache = self.lang_catalog.is_empty();
        self.lang_catalog_loading = true;
        self.lang_catalog_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            if load_cache {
                let cached =
                    cx.background_spawn(async { crate::lang_store::load_cached() }).await;
                if let Some(list) = cached {
                    let _ = this.update(cx, |this, cx| {
                        if this.lang_catalog.is_empty() {
                            this.lang_catalog = list;
                        }
                        cx.notify();
                    });
                }
            }
            let res = cx.background_spawn(async { crate::lang_store::fetch_catalog() }).await;
            let _ = this.update(cx, |this, cx| {
                this.lang_catalog_loading = false;
                match res {
                    Ok(list) => this.lang_catalog = list,
                    Err(e) => this.lang_catalog_error = Some(crate::i18n::say(&e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install_catalog_language(
        &mut self,
        entry: crate::lang_store::CatalogLanguage,
        cx: &mut Context<Self>,
    ) {
        if self.lang_installing.is_some() {
            return;
        }
        self.lang_installing = Some(entry.code.clone());
        self.lang_catalog_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    crate::lang_store::install_language(&entry).map(|(code, name)| {
                        crate::i18n::preload_user_language(&code);
                        let langs = crate::i18n::user_languages().0;
                        (code, name, langs)
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.lang_installing = None;
                match res {
                    Ok((code, _name, langs)) => {
                        this.installed_lang_codes.insert(code.clone());
                        this.langs = langs;
                        let mut g = General::get(cx);
                        g.language = code;
                        set_general(g, cx);
                    }
                    Err(e) => this.lang_catalog_error = Some(crate::i18n::say(&e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn publish_current_theme(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.theme_publishing {
            return;
        }
        let typed = self.theme_name.read(cx).value().trim().to_string();
        let name = if typed.is_empty() { crate::themes::next_name() } else { typed };
        let author = self.theme_author.read(cx).value().trim().to_string();
        let colors = crate::glass::base_of(cx).map(crate::themes::rgb_u32);
        let accent = crate::themes::rgb_u32(cx.theme().primary);
        let design = cx
            .try_global::<Appearance>()
            .and_then(|a| effective_export_design(a, dark));
        let req = crate::theme_store::SubmitRequest { name, author, dark, colors, accent, design };
        self.theme_publishing = true;
        self.theme_publish_pr = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx.background_spawn(async move { crate::theme_store::submit_theme(&req) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.theme_publishing = false;
                match res {
                    Ok(done) => {
                        this.theme_publish_open = false;
                        this.theme_name.update(cx, |i, cx| i.set_value("", window, cx));
                        this.theme_publish_pr = (!done.pr_url.is_empty()).then_some(done.pr_url);
                        this.look_note = Some(
                            match done.pr_number {
                                Some(n) => trf("Тема отправлена на модерацию (PR #{})", &[&n]),
                                None => tr("Тема отправлена на модерацию").to_string(),
                            }
                            .into(),
                        );
                    }
                    Err(e) => {
                        this.look_note = Some(trf("Не удалось опубликовать: {}", &[&crate::i18n::say(&e)]).into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Buttons for theme files, online catalog, 1-click publish, and result line.
    fn render_theme_files(&mut self, dark: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, fg) = (theme.muted_foreground, theme.border, theme.foreground);
        let name = self.theme_name.clone();
        let author = self.theme_author.clone();
        let filter = self.theme_filter.read(cx).value().trim().to_lowercase();
        let installed: std::collections::HashSet<(String, bool)> = [true, false]
            .into_iter()
            .flat_map(|d| crate::themes::user_themes(d).into_iter().map(move |t| (t.name, d)))
            .collect();
        let mut catalog_items: Vec<crate::theme_store::CatalogTheme> = self
            .theme_catalog
            .iter()
            .filter(|t| {
                filter.is_empty()
                    || t.name.to_lowercase().contains(&filter)
                    || t.author.to_lowercase().contains(&filter)
            })
            .cloned()
            .collect();
        let official = crate::theme_store::is_official_catalog();
        let sort = self.theme_sort;
        let (likes_ready, like_counts) = cx
            .try_global::<crate::likes_store::LikesState>()
            .map_or((false, crate::likes_store::LikeCounts::default()), |s| {
                (s.remote_loaded || !s.confirmed_at.is_empty(), s.counts.clone())
            });
        catalog_items.sort_by(|a, b| {
            let a_likes = if official && likes_ready { like_counts.get(LikeKind::Theme, &a.id) } else { 0 };
            let b_likes = if official && likes_ready { like_counts.get(LikeKind::Theme, &b.id) } else { 0 };
            crate::likes_store::compare_catalog_items(
                sort,
                a_likes,
                b_likes,
                a.published_at.as_deref(),
                b.published_at.as_deref(),
                &a.name,
                &b.name,
            )
        });
        let installing = self.theme_installing.clone();

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(div().w(crate::ui::s(180.)).child(Input::new(&name)))
                    .child(Button::new("theme-export").small().label(tr("Экспорт темы…")).on_click(cx.listener(
                        move |this, _, window, cx| {
                            let typed = this.theme_name.read(cx).value().trim().to_string();
                            let name = if typed.is_empty() { crate::themes::next_name() } else { typed };
                            let t = cx.theme();
                            let colors = crate::glass::base_of(cx).map(crate::themes::rgb_u32);
                            let accent = crate::themes::rgb_u32(t.primary);
                            let states = cx.try_global::<Appearance>().and_then(|a| a.user_theme(dark)).and_then(|u| u.states);
                            let design = cx
                                .try_global::<Appearance>()
                                .and_then(|a| effective_export_design(a, dark));
                            this.look_note = Some(match crate::themes::export(&name, dark, colors, accent, states, design) {
                                Ok(p) => trf("Сохранено: {}", &[&p.display()]),
                                Err(e) => trf("Не удалось сохранить: {}", &[&crate::i18n::say(&e)]),
                            }
                            .into());
                            this.scan_errors = crate::themes::scan_user();
                            this.theme_name.update(cx, |i, cx| i.set_value("", window, cx));
                            cx.notify();
                        },
                    )))
                    .child(
                        Button::new("theme-publish-toggle")
                            .small()
                            .icon(Lucide::Upload)
                            .selected(self.theme_publish_open)
                            .label(tr("Опубликовать…"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.theme_publish_open = !this.theme_publish_open;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("theme-catalog-toggle")
                            .small()
                            .icon(Lucide::Globe)
                            .when(!self.theme_catalog_open, |b| b.primary())
                            .selected(self.theme_catalog_open)
                            .label(tr("Каталог тем"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.theme_catalog_open = !this.theme_catalog_open;
                                if this.theme_catalog_open && this.theme_catalog.is_empty() {
                                    this.refresh_theme_catalog(cx);
                                } else {
                                    cx.notify();
                                }
                            })),
                    )
                    .child(Button::new("theme-import").small().label(tr("Импортировать…")).on_click(cx.listener(
                        |_, _, window, cx| {
                            let rx = cx.prompt_for_paths(PathPromptOptions {
                                files: true,
                                directories: false,
                                multiple: false,
                                prompt: Some(tr("Выбрать").into()),
                            });
                            cx.spawn_in(window, async move |this, cx| {
                                let Ok(Ok(Some(paths))) = rx.await else { return };
                                let Some(from) = paths.into_iter().next() else { return };
                                let result = cx.background_spawn(async move { crate::themes::import_file(&from) }).await;
                                let _ = this.update_in(cx, |this, _, cx| {
                                    this.look_note = Some(match result {
                                        Ok(list) => trf("Импортировано тем: {}", &[&list.len()]).into(),
                                        Err(e) => trf("Не удалось импортировать: {}", &[&crate::i18n::say(&e)]).into(),
                                    });
                                    this.scan_errors = crate::themes::scan_user();
                                    cx.notify();
                                });
                            })
                            .detach();
                        },
                    )))
                    .child(Button::new("theme-folder").small().ghost().label(tr("Открыть папку тем")).on_click(
                        cx.listener(|this, _, window, cx| {
                            this.open_folder(crate::themes::user_dir(), window, cx);
                        }),
                    )),
            )
            .when(self.theme_publish_open, |d| {
                d.child(
                    v_flex()
                        .gap_1p5()
                        .p_2p5()
                        .rounded_md()
                        .border_1()
                        .border_color(border)
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_2()
                                .items_center()
                                .child(div().w(crate::ui::s(200.)).child(Input::new(&author)))
                                .child(
                                    Button::new("theme-publish-send")
                                        .small()
                                        .primary()
                                        .disabled(self.theme_publishing)
                                        .label(if self.theme_publishing {
                                            tr("Отправка…")
                                        } else {
                                            tr("Отправить в каталог")
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.publish_current_theme(dark, window, cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr("Тема отправится как PR в kitsuneorg/folderfox-community и появится у всех после апрува.")),
                        ),
                )
            })
            .when_some(self.look_note.clone(), |d, n| {
                let pr = self.theme_publish_pr.clone();
                d.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_xs().text_color(muted).child(n))
                        .when_some(pr, |h, url| {
                            h.child(
                                Button::new("theme-publish-pr")
                                    .ghost()
                                    .xsmall()
                                    .icon(Lucide::ExternalLink)
                                    .label(tr("Открыть PR"))
                                    .on_click(move |_, _, cx| cx.open_url(&url)),
                            )
                        }),
                )
            })
            .when(self.theme_catalog_open, |d| {
                let loading = self.theme_catalog_loading;
                let err = self.theme_catalog_error.clone();
                d.child(
                    v_flex()
                        .gap_2()
                        .p_3()
                        .rounded_md()
                        .border_1()
                        .border_color(border)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(div().flex_1().text_xs().font_weight(FontWeight::MEDIUM).text_color(fg).child(tr("Каталог тем сообщества")))
                                .child(Self::catalog_sort_row(true, self.theme_sort, cx))
                                .child(
                                    Button::new("theme-catalog-refresh")
                                        .ghost()
                                        .xsmall()
                                        .icon(Lucide::RefreshCw)
                                        .disabled(loading)
                                        .label(if loading { tr("Загрузка…") } else { tr("Обновить") })
                                        .on_click(cx.listener(|this, _, _, cx| this.refresh_theme_catalog(cx))),
                                ),
                        )
                        .when_some(err, |box_d, e| {
                            box_d.child(div().text_xs().text_color(cx.theme().danger).child(e))
                        })
                        .when(catalog_items.is_empty() && !loading && self.theme_catalog_error.is_none(), |box_d| {
                            box_d.child(div().text_xs().text_color(muted).child(tr("Тем не найдено")))
                        })
                        .when(!catalog_items.is_empty(), |box_d| {
                            let mut grid = h_flex().gap_2().flex_wrap();
                            for item in catalog_items {
                                let is_installed = installed.contains(&(item.name.clone(), item.dark));
                                let busy = installing.as_deref() == Some(item.id.as_str());
                                let stripes = [item.colors[0], item.colors[1], item.colors[2], item.colors[5], item.accent];
                                let mode_badge = if item.dark { tr("Тёмная") } else { tr("Светлая") };
                                let btn_id = ElementId::Name(format!("theme-cat-install-{}", item.id).into());
                                let card_id = ElementId::Name(format!("theme-cat-card-{}", item.id).into());
                                let item_clone = item.clone();
                                grid = grid.child(
                                    v_flex()
                                        .id(card_id)
                                        .w(crate::ui::s(188.))
                                        .rounded_md()
                                        .overflow_hidden()
                                        .border_1()
                                        .border_color(border)
                                        .child(
                                            h_flex()
                                                .h(crate::ui::s(24.))
                                                .children(stripes.into_iter().map(|c| div().flex_1().h_full().bg(crate::themes::color(c)))),
                                        )
                                        .child(
                                            v_flex()
                                                .p_2()
                                                .gap_1()
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .child(div().flex_1().min_w_0().text_xs().font_weight(FontWeight::MEDIUM).truncate().child(item.name.clone()))
                                                        .child(div().text_xs().text_color(muted).child(mode_badge)),
                                                )
                                                .child(div().text_xs().text_color(muted).truncate().child(item.author.clone()))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .child(
                                                            Button::new(btn_id)
                                                                .xsmall()
                                                                .when(!is_installed, |b| b.primary())
                                                                .when(is_installed, |b| b.ghost())
                                                                .disabled(busy)
                                                                .label(if busy {
                                                                    tr("Установка…")
                                                                } else if is_installed {
                                                                    tr("Переустановить")
                                                                } else {
                                                                    tr("Установить")
                                                                })
                                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                                    this.install_catalog_theme(item_clone.clone(), window, cx);
                                                                })),
                                                        )
                                                        .when(official, |row| {
                                                            row.child(self.like_button(LikeKind::Theme, &item.id, cx))
                                                        }),
                                                ),
                                        ),
                                );
                            }
                            box_d.child(grid)
                        }),
                )
            })
            .children(
                self.scan_errors.iter().take(5).map(|e| div().text_xs().text_color(cx.theme().danger).child(trf("Пропущен файл {}", &[e]))),
            )
    }

    /// Collapsible online icon pack catalog panel under Scale & icon pack.
    fn render_icon_catalog(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, border, fg, danger) = (
            theme.muted_foreground,
            theme.border,
            theme.foreground,
            theme.danger,
        );
        let loading = self.icon_catalog_loading;
        let err = self.icon_catalog_error.clone();
        let installing = self.icon_installing.clone();
        let official = crate::icon_store::is_official_catalog();
        let sort = self.icon_sort;
        let (likes_ready, like_counts) = cx
            .try_global::<crate::likes_store::LikesState>()
            .map_or((false, crate::likes_store::LikeCounts::default()), |s| {
                (s.remote_loaded || !s.confirmed_at.is_empty(), s.counts.clone())
            });
        let mut items = self.icon_catalog.clone();
        items.sort_by(|a, b| {
            let a_likes = if official && likes_ready { like_counts.get(LikeKind::Icon, &a.id) } else { 0 };
            let b_likes = if official && likes_ready { like_counts.get(LikeKind::Icon, &b.id) } else { 0 };
            crate::likes_store::compare_catalog_items(
                sort,
                a_likes,
                b_likes,
                a.published_at.as_deref(),
                b.published_at.as_deref(),
                &a.name,
                &b.name,
            )
        });
        let mut panel = v_flex()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(border)
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .child(tr("Каталог иконок сообщества")),
                    )
                    .child(Self::catalog_sort_row(false, self.icon_sort, cx))
                    .child(
                        Button::new("icon-catalog-refresh")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::RefreshCw)
                            .disabled(loading)
                            .label(if loading { tr("Загрузка…") } else { tr("Обновить") })
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_icon_catalog(cx))),
                    ),
            )
            .when_some(err, |box_d, e| {
                box_d.child(div().text_xs().text_color(danger).child(e))
            })
            .when(items.is_empty() && !loading && self.icon_catalog_error.is_none(), |box_d| {
                box_d.child(div().text_xs().text_color(muted).child(tr("Наборов иконок не найдено")))
            });
        if !items.is_empty() {
            let mut list = v_flex().gap_1();
            for item in items {
                let folder = format!("catalog-{}", item.id);
                let is_installed = self.icon_packs.iter().any(|p| p == &folder);
                let busy = installing.as_deref() == Some(item.id.as_str());
                let count_text = item.count.map(|n| trf("Иконок: {}", &[&n]));
                let item_clone = item.clone();
                let row = h_flex()
                    .id(ElementId::Name(format!("icon-cat-row-{}", item.id).into()))
                    .gap_2()
                    .items_center()
                    .py_1()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(item.name.clone()),
                                    )
                                    .when_some(count_text, |h, c| {
                                        h.child(div().text_xs().text_color(muted).child(c))
                                    }),
                            )
                            .child(div().text_xs().text_color(muted).truncate().child(item.author.clone())),
                    )
                    .when(official, |row| {
                        row.child(self.like_button(LikeKind::Icon, &item.id, cx))
                    })
                    .child(
                        Button::new(ElementId::Name(format!("icon-cat-install-{}", item.id).into()))
                            .xsmall()
                            .when(!is_installed, |b| b.primary())
                            .when(is_installed, |b| b.ghost())
                            .disabled(busy)
                            .label(if busy {
                                tr("Установка…")
                            } else if is_installed {
                                tr("Переустановить")
                            } else {
                                tr("Установить")
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.install_catalog_icon_pack(item_clone.clone(), cx);
                            })),
                    );
                list = list.child(row);
            }
            panel = panel.child(list);
        }
        panel
    }

    /// Collapsible online language catalog panel for General -> Language.
    fn render_language_catalog_card(&mut self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, border, fg, danger) = (
            theme.muted_foreground,
            theme.border,
            theme.foreground,
            theme.danger,
        );
        let mut body = v_flex().gap_2().child(
            h_flex()
                .gap_2()
                .items_center()
                .flex_wrap()
                .child(
                    Button::new("lang-catalog-toggle")
                        .small()
                        .icon(Lucide::Globe)
                        .selected(self.lang_catalog_open)
                        .label(tr("Каталог языков"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.lang_catalog_open = !this.lang_catalog_open;
                            if this.lang_catalog_open && this.lang_catalog.is_empty() {
                                this.refresh_lang_catalog(cx);
                            } else {
                                cx.notify();
                            }
                        })),
                )
                .child(div().text_xs().text_color(muted).child(tr(
                    "Языковые пакеты сообщества из kitsuneorg/folderfox-community",
                ))),
        );
        if self.lang_catalog_open {
            let loading = self.lang_catalog_loading;
            let err = self.lang_catalog_error.clone();
            let installing = self.lang_installing.clone();
            let mut panel = v_flex()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(border)
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(fg)
                                .child(tr("Каталог языков сообщества")),
                        )
                        .child(
                            Button::new("lang-catalog-refresh")
                                .ghost()
                                .xsmall()
                                .icon(Lucide::RefreshCw)
                                .disabled(loading)
                                .label(if loading { tr("Загрузка…") } else { tr("Обновить") })
                                .on_click(cx.listener(|this, _, _, cx| this.refresh_lang_catalog(cx))),
                        ),
                )
                .when_some(err, |box_d, e| {
                    box_d.child(div().text_xs().text_color(danger).child(e))
                })
                .when(self.lang_catalog.is_empty() && !loading && self.lang_catalog_error.is_none(), |box_d| {
                    box_d.child(div().text_xs().text_color(muted).child(tr("Языков не найдено")))
                });
            if !self.lang_catalog.is_empty() {
                let mut list = v_flex().gap_1();
                for item in self.lang_catalog.clone() {
                    let is_installed = self.installed_lang_codes.contains(&item.code);
                    let busy = installing.as_deref() == Some(item.code.as_str());
                    let coverage = item.coverage.map(|c| trf("Переведено: {}%", &[&c]));
                    let item_clone = item.clone();
                    let row = h_flex()
                        .id(ElementId::Name(format!("lang-cat-row-{}", item.code).into()))
                        .gap_2()
                        .items_center()
                        .py_1()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .truncate()
                                                .child(format!("{} ({})", item.name, item.code)),
                                        )
                                        .when_some(coverage, |h, c| {
                                            h.child(div().text_xs().text_color(muted).child(c))
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .truncate()
                                        .child(item.author.clone()),
                                ),
                        )
                        .child(
                            Button::new(ElementId::Name(format!("lang-cat-install-{}", item.code).into()))
                                .xsmall()
                                .when(!is_installed, |b| b.primary())
                                .when(is_installed, |b| b.ghost())
                                .disabled(busy)
                                .label(if busy {
                                    tr("Установка…")
                                } else if is_installed {
                                    tr("Обновить")
                                } else {
                                    tr("Установить")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.install_catalog_language(item_clone.clone(), cx);
                                })),
                        );
                    list = list.child(row);
                }
                panel = panel.child(list);
            }
            body = body.child(panel);
        }
        self.settings_card("Каталог языков", body, cx)
    }

    /// Live design tokens: corner radius, island gap, density, borders,
    /// selection and tab shapes. Sliders preview instantly and save on release.
    fn render_design_studio(
        &mut self,
        current: &Appearance,
        dark: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        use crate::design::style::{
            BorderStyle, Density, DesignTabStyle, MAX_ISLANDS_GAP, MAX_RADIUS, SelectionStyle,
        };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let design = current.effective_design(dark);
        let mut layout = design_layout_or_default(&design);
        // Honor legacy `Appearance::radius` when no explicit layout override exists.
        layout.radius = crate::design::resolve::ResolvedDesign::from_appearance(current, dark).radius;
        let dirty = self.glass_dirty.clone();
        let slider = |id: &'static str, value: f32, set: Rc<dyn Fn(&mut Appearance, f32)>, cx: &App| -> AnyElement {
            let (slid, released) = (dirty.clone(), dirty.clone());
            crate::ui::slider(
                id,
                value,
                crate::ui::s(240.),
                Rc::new(move |frac, window, cx| {
                    let mut next = cx.try_global::<Appearance>().cloned().unwrap_or_default();
                    set(&mut next, frac);
                    slid.set(true);
                    crate::settings::show_appearance(next, Some(window), cx);
                }),
                Some(Rc::new(move |_, cx| {
                    if !released.take() {
                        return;
                    }
                    let shown = cx.try_global::<Appearance>().cloned().unwrap_or_default();
                    crate::settings::save_appearance(&shown);
                })),
                cx,
            )
            .into_any_element()
        };
        let label_col = |text: &'static str| {
            div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(text))
        };

        let radius_slider = {
            let set_dark = dark;
            slider(
                "design-radius",
                (layout.radius / MAX_RADIUS).clamp(0., 1.),
                Rc::new(move |a, frac| {
                    let radius = (frac * MAX_RADIUS).round();
                    with_design_layout(a, set_dark, |l| l.radius = radius);
                    a.radius = None;
                }),
                cx,
            )
        };
        let gap_slider = {
            let set_dark = dark;
            slider(
                "design-islands-gap",
                (layout.islands_gap / MAX_ISLANDS_GAP).clamp(0., 1.),
                Rc::new(move |a, frac| {
                    let gap = (frac * MAX_ISLANDS_GAP).round();
                    with_design_layout(a, set_dark, |l| l.islands_gap = gap);
                }),
                cx,
            )
        };

        let mut body = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child(label_col("Скругление углов"))
                    .child(radius_slider)
                    .child(div().text_sm().child(format!("{} px", layout.radius.round()))),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child(label_col("Зазор между островками"))
                    .child(gap_slider)
                    .child(div().text_sm().child(format!("{} px", layout.islands_gap.round()))),
            );

        let mut density_row = h_flex().gap_1().flex_wrap();
        for (i, label) in ["Компактная", "Обычная", "Свободная"].into_iter().enumerate() {
            let choice = i;
            let next = appearance_with_layout(current, dark, move |l| {
                l.density = match choice {
                    0 => Density::Compact,
                    1 => Density::Normal,
                    _ => Density::Cozy,
                };
            });
            let selected = matches!(
                (i, &layout.density),
                (0, Density::Compact) | (1, Density::Normal) | (2, Density::Cozy)
            );
            density_row = density_row.child(
                Button::new(("design-density", i))
                    .small()
                    .label(tr(label))
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        body = body.child(
            h_flex()
                .flex_wrap()
                .gap_3()
                .items_center()
                .child(label_col("Плотность"))
                .child(density_row),
        );

        let mut border_row = h_flex().gap_1().flex_wrap();
        for (i, label) in ["Без рамок", "Тонкие", "Чёткие"].into_iter().enumerate() {
            let choice = i;
            let next = appearance_with_layout(current, dark, move |l| {
                l.border_style = match choice {
                    0 => BorderStyle::None,
                    1 => BorderStyle::Hairline,
                    _ => BorderStyle::Crisp,
                };
            });
            let selected = matches!(
                (i, &layout.border_style),
                (0, BorderStyle::None) | (1, BorderStyle::Hairline) | (2, BorderStyle::Crisp)
            );
            border_row = border_row.child(
                Button::new(("design-border", i))
                    .small()
                    .label(tr(label))
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        body = body.child(
            h_flex()
                .flex_wrap()
                .gap_3()
                .items_center()
                .child(label_col("Рамки"))
                .child(border_row),
        );

        let mut selection_row = h_flex().gap_1().flex_wrap();
        for (i, label) in ["Заливка", "Контур", "Полоса слева", "Капсула"].into_iter().enumerate() {
            let choice = i;
            let next = appearance_with_layout(current, dark, move |l| {
                l.selection_style = match choice {
                    0 => SelectionStyle::Fill,
                    1 => SelectionStyle::Outline,
                    2 => SelectionStyle::LeftBar,
                    _ => SelectionStyle::Pill,
                };
            });
            let selected = matches!(
                (i, &layout.selection_style),
                (0, SelectionStyle::Fill)
                    | (1, SelectionStyle::Outline)
                    | (2, SelectionStyle::LeftBar)
                    | (3, SelectionStyle::Pill)
            );
            selection_row = selection_row.child(
                Button::new(("design-selection", i))
                    .small()
                    .label(tr(label))
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        body = body.child(
            h_flex()
                .flex_wrap()
                .gap_3()
                .items_center()
                .child(label_col("Выделение"))
                .child(selection_row),
        );

        let mut tab_row = h_flex().gap_1().flex_wrap();
        for (i, label) in ["Встроенные", "Подчёркнутые", "Капсулы"].into_iter().enumerate() {
            let choice = i;
            let next = appearance_with_layout(current, dark, move |l| {
                l.tab_style = match choice {
                    0 => DesignTabStyle::Attached,
                    1 => DesignTabStyle::Underline,
                    _ => DesignTabStyle::Pill,
                };
            });
            let selected = matches!(
                (i, &layout.tab_style),
                (0, DesignTabStyle::Attached) | (1, DesignTabStyle::Underline) | (2, DesignTabStyle::Pill)
            );
            tab_row = tab_row.child(
                Button::new(("design-tabs", i))
                    .small()
                    .label(tr(label))
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        body = body.child(
            h_flex()
                .flex_wrap()
                .gap_3()
                .items_center()
                .child(label_col("Вид вкладок"))
                .child(tab_row),
        );
        if General::get(cx).ui.tab_style == "vertical" {
            body = body.child(div().text_xs().text_color(muted).child(tr(
                "Сейчас включены вертикальные вкладки в боковой панели: они заменяют верхние вкладки.",
            )));
        }
        if current.design.is_some() || current.radius.is_some() {
            let mut next = current.clone();
            next.design = None;
            next.radius = None;
            body = body.child(
                Button::new("design-reset")
                    .small()
                    .ghost()
                    .icon(Lucide::Undo)
                    .label(tr("Сбросить стиль"))
                    .on_click(cx.listener(move |_, _, window, cx| {
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        self.settings_card("Стиль интерфейса", body, cx)
    }

    #[inline(never)]
    fn render_palette_card(
        &mut self,
        current: &Appearance,
        dark: bool,
        base: [Hsla; 6],
        mode_key: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, primary) = (theme.muted_foreground, theme.border, theme.primary);
        let mut modes = h_flex().flex_wrap().gap_1();
        for (i, (mode, label)) in [("system", tr("Как в системе")), ("light", tr("Светлая")), ("dark", tr("Тёмная"))]
            .into_iter()
            .enumerate()
        {
            let on = current.mode == mode || (mode == "system" && current.mode.is_empty());
            let next = Appearance { mode: mode.to_string(), ..current.clone() };
            modes = modes.child(Button::new(("mode", i)).small().label(label).selected(on).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.pickers.clear();
                    apply_appearance(next.clone(), Some(window), cx)
                },
            )));
        }

        let own_colors = |a: &Appearance| {
            let mut a = a.clone();
            a.colors.retain(|k, _| !k.starts_with(&format!("{mode_key}.")));
            a
        };
        let filter = self.theme_filter.read(cx).value().trim().to_lowercase();
        let matches_theme = |raw: &str, shown: &str| -> bool {
            filter.is_empty() || raw.to_lowercase().contains(&filter) || shown.to_lowercase().contains(&filter)
        };
        type Choice = (Option<String>, SharedString, Option<[u32; 6]>, bool);
        let mut groups: Vec<(&'static str, Vec<Choice>)> = Vec::new();
        let mut builtin = Vec::new();
        if matches_theme("Стандартная", tr("Стандартная")) {
            builtin.push((None, tr("Стандартная").into(), None, false));
        }
        for p in crate::themes::PRESETS.iter().filter(|p| !p.community && p.dark == dark) {
            let shown = tr(p.name);
            if matches_theme(p.name, shown) {
                builtin.push((Some(p.key.to_string()), shown.into(), Some(p.colors), p.accent.is_some()));
            }
        }
        if !builtin.is_empty() {
            groups.push(("Встроенные", builtin));
        }
        let mut community_choices = Vec::new();
        for p in crate::themes::PRESETS.iter().filter(|p| p.community && p.dark == dark) {
            let shown = tr(p.name);
            if matches_theme(p.name, shown) {
                community_choices.push((Some(p.key.to_string()), shown.into(), Some(p.colors), p.accent.is_some()));
            }
        }
        if !community_choices.is_empty() {
            groups.push(("Сообщество", community_choices));
        }
        let mut user_choices = Vec::new();
        for t in crate::themes::user_themes(dark) {
            if matches_theme(&t.name, &t.name) {
                user_choices.push((
                    Some(format!("{}{}", crate::themes::USER_PREFIX, t.name)),
                    t.name.into(),
                    Some(t.colors),
                    t.accent.is_some(),
                ));
            }
        }
        if !user_choices.is_empty() {
            groups.push(("Пользовательские", user_choices));
        }
        let mut palettes = v_flex().gap_3();
        let mut idx = 0usize;
        for (title, choices) in groups {
            let mut row = h_flex().gap_2().flex_wrap();
            for (key, name, colors, theme_accent) in choices {
                let i = idx;
                idx += 1;
                let on = current.preset_of(dark) == key.as_deref();
                let mut next = own_colors(current);
                if dark {
                    next.dark_preset = key;
                } else {
                    next.light_preset = key;
                }
                if theme_accent {
                    next.accent = None;
                }
                if let Some(d) = next.design.as_mut() {
                    d.surface = None;
                    if d.is_empty() {
                        next.design = None;
                    }
                }
                let stripes: Vec<Hsla> = match colors {
                    Some(c) => vec![c[0], c[1], c[2], c[5]].into_iter().map(crate::themes::color).collect(),
                    None => Vec::new(),
                };
                let tip_name = name.clone();
                row = row.child(
                    v_flex()
                        .id(("palette", i))
                        .w(crate::ui::s(136.))
                        .rounded_md()
                        .overflow_hidden()
                        .border_2()
                        .border_color(if on { primary } else { border })
                        .cursor_pointer()
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(tip_name.clone()).build(window, cx)
                        })
                        .child(
                            h_flex()
                                .h(crate::ui::s(26.))
                                .when(stripes.is_empty(), |d| d.bg(base[0]))
                                .children(stripes.into_iter().map(|c| div().flex_1().h_full().bg(c))),
                        )
                        .child(div().px_1p5().py_0p5().text_xs().truncate().child(name))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if on {
                                return;
                            }
                            this.pickers.clear();
                            apply_appearance(next.clone(), Some(window), cx)
                        })),
                );
            }
            palettes = palettes
                .child(v_flex().gap_1().child(div().text_xs().text_color(muted).child(tr(title))).child(row));
        }
        let palette_filter = h_flex()
            .gap_2()
            .items_center()
            .child(div().w(crate::ui::s(240.)).child(Input::new(&self.theme_filter)));
        let theme_files = self.render_theme_files(dark, cx).into_any_element();

        self.settings_card(
            "Тема и палитра",
            v_flex()
                .gap_3()
                .child(modes)
                .child(palette_filter)
                .child(palettes)
                .child(theme_files),
            cx,
        )
        .into_any_element()
    }

    #[inline(never)]
    fn render_colors_card(
        &mut self,
        current: &Appearance,
        dark: bool,
        base: [Hsla; 6],
        mode_key: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, primary, fg) = (theme.muted_foreground, theme.border, theme.primary, theme.foreground);
        let mut own = v_flex().gap_1();
        for (i, (role, label)) in crate::themes::ROLES.iter().enumerate() {
            let state = self.picker(role, base[i], window, cx);
            let set = current.colors.contains_key(&format!("{mode_key}.{role}"));
            own = own.child(
                h_flex()
                    .gap_3()
                    .child(ColorPicker::new(&state))
                    .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(label)))
                    .when(set, |d| d.child(div().text_xs().text_color(muted).child(tr("свой")))),
            );
        }
        let mut reset = current.clone();
        reset.colors.retain(|k, _| !k.starts_with(&format!("{mode_key}.")));
        let has_own = reset.colors.len() != current.colors.len();

        let mut accents = h_flex().gap_2().flex_wrap().items_center();
        let default = Appearance { accent: None, ..current.clone() };
        let system = Appearance { accent: Some("system".into()), ..current.clone() };
        let system_on = current.accent.as_deref() == Some("system");
        accents = accents.child(
            Button::new("accent-system").small().label(tr("Системный")).selected(system_on).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.pickers.clear();
                    apply_appearance(system.clone(), Some(window), cx)
                },
            )),
        );
        if system_on {
            accents = accents.child(match crate::sysaccent::system_accent() {
                Some(rgb) => div().size_6().rounded_full().bg(gpui_kit::rgb(rgb)).border_1().border_color(border).into_any_element(),
                None => div().text_xs().text_color(muted).child(tr("система не сообщает цвет")).into_any_element(),
            });
        }
        accents = accents.child(
            Button::new("accent-none").small().label(tr("Как в теме")).selected(current.accent.is_none()).on_click(
                cx.listener(move |this, _, window, cx| {
                    this.pickers.clear();
                    apply_appearance(default.clone(), Some(window), cx)
                }),
            ),
        );
        for (i, (name, hex)) in ACCENTS.into_iter().enumerate() {
            let color: Hsla = gpui_kit::rgb(u32::from_str_radix(hex, 16).unwrap_or(0)).into();
            let on = current.accent.as_deref() == Some(hex);
            let next = Appearance { accent: Some(hex.to_string()), ..current.clone() };
            accents = accents.child(
                div()
                    .id(("accent", i))
                    .size_6()
                    .rounded_full()
                    .bg(color)
                    .border_2()
                    .border_color(if on { fg } else { transparent_black() })
                    .cursor_pointer()
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tr(name)).build(window, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pickers.clear();
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        let accent_state = self.picker("accent", primary, window, cx);
        let accent_extracting = self.accent_extracting;
        accents = accents
            .child(div().w(crate::ui::s(8.)))
            .child(ColorPicker::new(&accent_state))
            .child(div().text_xs().text_color(muted).child(tr("любой цвет")))
            .child(
                Button::new("accent-from-wallpaper")
                    .small()
                    .ghost()
                    .icon(Lucide::Image)
                    .disabled(accent_extracting)
                    .label(tr("Акцент из обоев"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.extract_accent_from_wallpaper(window, cx);
                    })),
            );

        let resolved_radius = crate::design::resolve::ResolvedDesign::from_appearance(current, dark).radius;
        let has_radius_override = current.radius.is_some()
            || current.design.as_ref().and_then(|d| d.layout.as_ref()).is_some();
        let mut radii = h_flex().flex_wrap().gap_1();
        for (i, (r, label)) in
            [(None, tr("Как в теме")), (Some(0.), tr("Без")), (Some(3.), "3"), (Some(6.), "6"), (Some(10.), "10")]
                .into_iter()
                .enumerate()
        {
            let mut next = current.clone();
            next.radius = None;
            let selected = match r {
                None => !has_radius_override,
                Some(val) => has_radius_override && (resolved_radius - val).abs() < 0.5,
            };
            match r {
                None => {
                    if let Some(d) = next.design.as_mut() {
                        if let Some(layout) = d.layout.as_mut() {
                            layout.radius = crate::design::style::DesignLayout::default().radius;
                            if *layout == crate::design::style::DesignLayout::default() {
                                d.layout = None;
                            }
                        }
                        if d.is_empty() {
                            next.design = None;
                        }
                    }
                }
                Some(val) => {
                    with_design_layout(&mut next, dark, |l| l.radius = val);
                }
            }
            radii = radii.child(
                Button::new(("radius", i))
                    .small()
                    .label(label)
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, window, cx| apply_appearance(next.clone(), Some(window), cx))),
            );
        }

        let ratio = crate::design::tokens::contrast_ratio(
            crate::themes::rgb_u32(base[2]),
            crate::themes::rgb_u32(base[0]),
        );
        let ok = ratio >= 4.5;

        self.settings_card(
            "Цвета и скругление",
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(div().text_xs().text_color(muted).child(if dark {
                            tr("Свои цвета для тёмной темы")
                        } else {
                            tr("Свои цвета для светлой темы")
                        }))
                        .when(has_own, |d| {
                            d.child(Button::new("own-reset").xsmall().ghost().label(tr("Сбросить")).on_click(
                                cx.listener(move |this, _, window, cx| {
                                    this.pickers.clear();
                                    apply_appearance(reset.clone(), Some(window), cx)
                                }),
                            ))
                        }),
                )
                .child(own)
                .child(
                    div()
                        .text_xs()
                        .text_color(if ok { cx.theme().success } else { cx.theme().warning })
                        .child(trf(
                            "Текст на основном фоне: {}:1 ({})",
                            &[&format!("{ratio:.1}"), &(if ok { "AA" } else { "< AA" })],
                        )),
                )
                .child(div().text_xs().text_color(muted).child(tr("Акцентный цвет")))
                .child(accents)
                .when_some(self.accent_note.clone(), |d, note| {
                    d.child(div().text_xs().text_color(muted).child(note))
                })
                .child(div().text_xs().text_color(muted).child(tr("Скругление углов")))
                .child(radii),
            cx,
        )
        .into_any_element()
    }

    #[inline(never)]
    fn render_fonts_card(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_fonts(window, cx);
        let font_row = |label: &'static str, state: &FontSelect| {
            h_flex()
                .flex_wrap()
                .gap_3()
                .items_center()
                .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(label)))
                .child(
                    gpui_kit::component::select::Select::new(state)
                        .small()
                        .menu_width(crate::ui::s(320.))
                        .search_placeholder(tr("Поиск шрифта"))
                        .w(crate::ui::s(260.)),
                )
        };
        let fonts_body = match &self.fonts {
            Some(f) => v_flex()
                .gap_2()
                .child(font_row("Шрифт интерфейса", &f.ui))
                .child(font_row("Моноширинный шрифт", &f.mono)),
            None => v_flex(),
        };
        self.settings_card("Шрифты", fonts_body, cx).into_any_element()
    }

    #[inline(never)]
    fn render_scale_and_icons_card(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let scale_card = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child({
                        let (min, max) = (crate::ui::SCALE_MIN, crate::ui::SCALE_MAX);
                        let shown = self.scale_pending.get().unwrap_or(crate::pane::ui_scale(cx));
                        let (pending, release) = (self.scale_pending.clone(), self.scale_pending.clone());
                        let view = cx.entity().downgrade();
                        crate::ui::slider(
                            "ui-scale-slider",
                            (shown - min) / (max - min),
                            crate::ui::s(260.),
                            Rc::new(move |frac, _, cx| {
                                let scale = ((min + frac * (max - min)) * 20.).round() / 20.;
                                pending.set(Some(scale));
                                let _ = view.update(cx, |_, cx| cx.notify());
                            }),
                            Some(Rc::new(move |_, cx| {
                                if let Some(scale) = release.take() {
                                    let mut mode = crate::workspace::scale_mode(cx);
                                    mode.manual = Some(scale);
                                    crate::workspace::set_scale_mode(mode, cx);
                                    cx.refresh_windows();
                                }
                            })),
                            cx,
                        )
                    })
                    .child(div().text_sm().child(format!(
                        "{}%",
                        (self.scale_pending.get().unwrap_or(crate::pane::ui_scale(cx)) * 100.).round()
                    )))
                    .child({
                        let auto_on = crate::workspace::scale_mode(cx).manual.is_none();
                        let label = format!("{} ({}%)", tr("Авто"), (crate::workspace::scale_mode(cx).auto * 100.).round());
                        Button::new("ui-scale-auto").xsmall().ghost().selected(auto_on).label(label).on_click(cx.listener(
                            |_, _, _, cx| {
                                let mut mode = crate::workspace::scale_mode(cx);
                                mode.manual = None;
                                crate::workspace::set_scale_mode(mode, cx);
                                cx.refresh_windows();
                            },
                        ))
                    }),
            )
            .child(div().text_xs().text_color(muted).child(
                tr("Масштаб меняет интерфейс: меню, панели, вкладки, предпросмотр. «Авто» подбирает его по размеру экрана. Также Ctrl+= / Ctrl+- / Ctrl+0 (авто). Размер файлов в списке — отдельно: Ctrl+колесо мыши или ползунок справа внизу."),
            ));

        let (icon_packs, preview) = {
            let general = General::get(cx);
            let current = crate::icon_theme::canonical_setting(&general.icon_pack);
            let shown = self.pack_hover.clone().unwrap_or_else(|| current.clone());
            self.ensure_pack_preview(&shown, cx);
            let preview = self.render_pack_preview(&shown, cx);
            let mut row = h_flex().gap_1().flex_wrap();
            let mut choices: Vec<(String, String)> = vec![("builtin".into(), tr("Встроенные").to_string())];
            if cfg!(all(unix, not(target_os = "macos"))) {
                choices.push(("system".into(), tr("Системная тема").to_string()));
                for t in crate::icon_theme::installed_themes() {
                    choices.push((format!("theme:{}", t.id), t.name));
                }
            }
            for pack in &self.icon_packs {
                choices.push((pack.clone(), pack.clone()));
            }
            for (i, (value, label)) in choices.into_iter().enumerate() {
                let selected = current == value;
                let hover_value = value.clone();
                let next = General { icon_pack: value, ..general.clone() };
                row = row.child(
                    div()
                        .id(("icon-pack-w", i))
                        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            if *hovered {
                                this.pack_hover = Some(hover_value.clone());
                            } else if this.pack_hover.as_ref() == Some(&hover_value) {
                                this.pack_hover = None;
                            }
                            cx.notify();
                        }))
                        .child(
                            Button::new(("icon-pack", i))
                                .small()
                                .label(label)
                                .selected(selected)
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    set_general(next.clone(), cx);
                                    crate::icons::IconCache::global(cx).update(cx, |c, cx| {
                                        c.clear_cache(cx);
                                        cx.notify();
                                    });
                                    cx.refresh_windows();
                                })),
                        ),
                );
            }
            let list = row
                .child(
                    Button::new("icon-pack-dir")
                        .small()
                        .ghost()
                        .label(tr("Открыть папку пакетов"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let dir = if cfg!(all(unix, not(target_os = "macos"))) {
                                crate::icon_theme::user_icons_dir()
                            } else {
                                crate::icon_theme::icons_dir()
                            };
                            this.open_folder(dir, window, cx);
                        })),
                )
                .child(
                    Button::new("icon-pack-rescan")
                        .small()
                        .ghost()
                        .label(tr("Обновить список"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            crate::icon_theme::rescan();
                            this.icon_packs = crate::icon_theme::list_packs();
                            crate::icons::IconCache::global(cx).update(cx, |c, cx| {
                                c.clear_cache(cx);
                                cx.notify();
                            });
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("icon-catalog-toggle")
                        .small()
                        .icon(Lucide::Globe)
                        .selected(self.icon_catalog_open)
                        .label(tr("Каталог иконок"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.icon_catalog_open = !this.icon_catalog_open;
                            if this.icon_catalog_open && this.icon_catalog.is_empty() {
                                this.refresh_icon_catalog(cx);
                            } else {
                                cx.notify();
                            }
                        })),
                );
            (list, preview)
        };
        let mut icon_section = v_flex().gap_2().child(icon_packs).child(preview);
        if self.icon_catalog_open {
            icon_section = icon_section.child(self.render_icon_catalog(cx));
        }

        self.settings_card(
            "Масштаб и набор иконок",
            v_flex()
                .gap_3()
                .child(scale_card)
                .child(div().h(px(1.)).bg(border))
                .child(div().text_xs().text_color(muted).child(tr("Набор иконок")))
                .child(icon_section),
            cx,
        )
        .into_any_element()
    }

    #[inline(never)]
    fn render_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = cx.try_global::<Appearance>().cloned().unwrap_or_default();
        let dark = cx.theme().mode.is_dark();
        let base = crate::glass::base_of(cx);
        let mode_key = if dark { "dark" } else { "light" };

        let palette_card = self.render_palette_card(&current, dark, base, mode_key, cx);
        let colors_card = self.render_colors_card(&current, dark, base, mode_key, window, cx);
        let design_body = self.render_design_studio(&current, dark, cx);
        let glass_body = self.render_glass(&current, window, cx);
        let fonts_card = self.render_fonts_card(window, cx);
        let motion_body = self.render_motion(cx);
        let scale_icons_card = self.render_scale_and_icons_card(cx);

        v_flex()
            .gap_4()
            .child(palette_card)
            .child(colors_card)
            .child(self.settings_card("Стиль интерфейса", design_body, cx))
            .child(self.settings_card("Стекло и металл", glass_body, cx))
            .child(fonts_card)
            .child(self.settings_card("Движение", motion_body, cx))
            .child(scale_icons_card)
    }

    /// A row of sample icons drawn with icon pack `value` (see `icon_theme::SAMPLES`).
    fn render_pack_preview(&self, value: &str, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let px_size = crate::ui::s(PACK_PREVIEW_PX as f32);
        let mut row = h_flex().flex_wrap().gap_2().items_center().min_h(px_size + crate::ui::s(16.));
        if matches!(crate::icon_theme::parse_setting(value), crate::icon_theme::Mode::Builtin) {
            // The built-in pack draws its own icons: a folder and a generic file.
            return row
                .child(Icon::new(IconName::Folder).size(px_size).text_color(muted))
                .child(Icon::new(IconName::File).size(px_size).text_color(muted));
        }
        let Some(images) = self.pack_preview.get(value) else {
            return row.child(div().text_xs().text_color(muted).child("…"));
        };
        for (sample, image) in crate::icon_theme::SAMPLES.iter().zip(images) {
            row = row.child(match image {
                Some(image) => img(image.clone()).size(px_size).flex_shrink_0().into_any_element(),
                None => Icon::new(if sample.is_dir { IconName::Folder } else { IconName::File })
                    .size(px_size)
                    .text_color(border)
                    .into_any_element(),
            });
        }
        row
    }

    fn render_hidden_drives_section(&mut self, cx: &mut Context<Self>) -> Div {
        let general = General::get(cx);
        if general.ui.hidden_drives.is_empty() {
            return div();
        }
        let mut rows = v_flex().gap_1();
        for (i, raw) in general.ui.hidden_drives.iter().enumerate() {
            let path = std::path::PathBuf::from(raw);
            let shown = crate::place_names::display_or(&path, raw.clone(), cx);
            let target = path.clone();
            rows = rows.child(
                h_flex()
                    .id(("hidden-drive", i))
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(shown))
                    .child(
                        Button::new(("hidden-drive-show", i))
                            .small()
                            .label(tr("Показать"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let mut g = General::get(cx);
                                g.ui.toggle_hidden_drive(&target);
                                set_general(g, cx);
                            })),
                    ),
            );
        }
        let body = v_flex().gap_2().child(rows).child(
            Button::new("hidden-drives-show-all")
                .small()
                .label(tr("Показать все"))
                .on_click(cx.listener(|_, _, _, cx| {
                    let mut g = General::get(cx);
                    g.ui.hidden_drives.clear();
                    set_general(g, cx);
                })),
        );
        self.settings_card("Скрытые диски", body, cx)
    }

    fn settings_card(&self, title: &'static str, body: Div, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let card = v_flex()
            .w_full()
            .p_4()
            .gap_3()
            .rounded_lg()
            .bg(crate::glass::panel(cx))
            .border_1()
            .border_color(theme.border)
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(tr(title)))
            .child(body);
        if self.found.borrow().is_some() && self.query_matches(title, None) {
            if let Some(found) = self.found.borrow_mut().as_mut() {
                found.push((self.found_tab.get(), card.into_any_element()));
            }
            return div();
        }
        card
    }

    /// While collecting search results: whether `label` or `hint` (in the
    /// interface language or in the original) contains the query.
    fn query_matches(&self, label: &'static str, hint: Option<&'static str>) -> bool {
        let q = self.found_query.borrow();
        matches_setting(label, &q) || hint.is_some_and(|h| matches_setting(h, &q))
    }

    /// Search results: every matching option row and every card whose title
    /// matches, grouped by section, plus matching keyboard commands.
    fn render_search_results(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        *self.found_query.borrow_mut() = query.to_string();
        *self.found.borrow_mut() = Some(Vec::new());
        for page in Page::ALL.into_iter().filter(|p| p.searchable()) {
            self.found_tab.set(page);
            // The section's own tree is not kept: only the matches handed over count.
            let _ = self.render_page(page, window, cx);
        }
        let mut hits = self.found.borrow_mut().take().unwrap_or_default();
        let keys = keymap::rows(cx).iter().filter(|r| matches_command(r.0, query)).count();
        let mut list = v_flex().w_full().gap_3();
        let mut any = keys > 0;
        for tab in Page::ALL {
            let links: Vec<_> = SEARCH_LINKS.iter().enumerate().filter_map(|(i, &(page, title, keywords, aliases))| {
                if page != tab || !(matches_setting(title, query) || matches_setting(keywords, query) || aliases.contains(query)) {
                    return None;
                }
                Some(Button::new(("settings-link", i)).ghost().small().label(tr(title))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.query_input.update(cx, |input, cx| input.set_value("", window, cx));
                        this.open_page(page, cx);
                    })))
            }).collect();
            let items: Vec<AnyElement> = hits.extract_if(.., |(t, _)| *t == tab).map(|(_, e)| e).collect();
            if items.is_empty() && links.is_empty() && !matches_setting(tab.title(), query) {
                continue;
            }
            any = true;
            list = list.child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .id(("set-found-tab", tab as usize))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .cursor_pointer()
                            .child(tr(tab.title()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.query_input.update(cx, |i, cx| i.set_value("", window, cx));
                                this.open_page(tab, cx);
                            })),
                    )
                    .when(!links.is_empty(), |d| d.child(h_flex().flex_wrap().gap_1().children(links)))
                    .children(items),
            );
        }
        if !any {
            return div().text_sm().text_color(muted).child(tr("Ничего не найдено")).into_any_element();
        }
        if keys > 0 {
            let q = query.to_string();
            list = list.child(
                v_flex().gap_1().child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(tr("Горячие клавиши"))).child(
                    Button::new("set-found-keys")
                        .ghost()
                        .small()
                        .label(trf("Команд найдено: {}", &[&keys.to_string()]))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.filter.update(cx, |i, cx| i.set_value(q.clone(), window, cx));
                            this.query_input.update(cx, |i, cx| i.set_value("", window, cx));
                            this.open_page(Page::Keys, cx);
                        })),
                ),
            );
        }
        list.into_any_element()
    }

    /// Every user-facing setting that differs from its default, with a
    /// one-click reset per row and a page badge that jumps straight there.
    fn render_changed_settings(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let general = General::get(cx);
        let appearance = cx
            .try_global::<Appearance>()
            .cloned()
            .unwrap_or_else(|| Appearance::default().with_defaults(None));
        let preview = PreviewSettings::get(cx);
        let changed = collect_changed_settings(&general, &appearance, &preview);
        let theme = cx.theme();
        let (muted, border, primary, accent_bg) =
            (theme.muted_foreground, theme.border, theme.primary, theme.accent);
        if changed.is_empty() {
            return v_flex()
                .w_full()
                .items_center()
                .justify_center()
                .py_8()
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(tr("Все настройки соответствуют значениям по умолчанию")),
                )
                .into_any_element();
        }
        let mut list = v_flex().w_full().gap_2();
        for (i, item) in changed.into_iter().enumerate() {
            let (page, reset, label) = (item.page, item.reset, item.label);
            let current_summary = item.current_summary;
            let default_summary = item.default_summary;
            list = list.child(
                h_flex()
                    .id(("changed-setting", i))
                    .gap_3()
                    .items_center()
                    .p_3()
                    .rounded_lg()
                    .bg(crate::glass::panel(cx))
                    .border_1()
                    .border_color(border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(tr(label)),
                                    )
                                    .child(
                                        div()
                                            .id(("changed-page", i))
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_md()
                                            .bg(accent_bg)
                                            .text_xs()
                                            .text_color(primary)
                                            .cursor_pointer()
                                            .child(tr(page.title()))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.query_input.update(cx, |input, cx| {
                                                    input.set_value("", window, cx)
                                                });
                                                this.only_changed = false;
                                                this.open_page(page, cx);
                                            })),
                                    ),
                            )
                            .child(
                                div().text_xs().text_color(muted).child(format!(
                                    "{}: {}",
                                    tr("Сейчас"),
                                    current_summary
                                )),
                            )
                            .child(
                                div().text_xs().text_color(muted).child(format!(
                                    "{}: {}",
                                    tr("По умолчанию"),
                                    default_summary
                                )),
                            ),
                    )
                    .child(
                        Button::new(("changed-reset", i))
                            .xsmall()
                            .ghost()
                            .label("↺")
                            .named_tooltip(tr("Сбросить"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let before_general = General::get(cx);
                                let before_appearance = cx
                                    .try_global::<Appearance>()
                                    .cloned()
                                    .unwrap_or_else(|| Appearance::default().with_defaults(None));
                                let before_preview = PreviewSettings::get(cx);
                                let mut general = before_general.clone();
                                let mut appearance = before_appearance.clone();
                                let mut preview = before_preview.clone();
                                reset_changed(reset, &mut general, &mut appearance, &mut preview);
                                if general != before_general {
                                    set_general(general, cx);
                                }
                                if appearance != before_appearance {
                                    this.pickers.clear();
                                    apply_appearance(appearance, Some(window), cx);
                                }
                                if preview != before_preview {
                                    set_preview_settings(preview, cx);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        list.into_any_element()
    }

    /// Window materials: the switch, samples of the presets, opacity and the
    /// own material. Every change shows at once in the window around.
    fn render_glass(&mut self, current: &Appearance, window: &mut Window, cx: &mut Context<Self>) -> Div {
        use crate::design::style::ContrastPolicy;
        use crate::glass;
        fn policy_at(i: usize) -> ContrastPolicy {
            match i {
                0 => ContrastPolicy::Warn,
                1 => ContrastPolicy::Protect,
                _ => ContrastPolicy::HighContrast,
            }
        }
        let theme = cx.theme();
        let (muted, border, primary, warning, danger) =
            (theme.muted_foreground, theme.border, theme.primary, theme.warning, theme.danger);
        let dark = theme.mode.is_dark();
        let g = current.glass.clone();
        let effective_surface = current.effective_design(dark).surface;
        let effective_on = glass::surface_is_active(&g, effective_surface.as_ref());
        let effective_policy = effective_surface
            .as_ref()
            .map_or(g.contrast_policy, |s| s.contrast_policy);
        let effective_rim = effective_surface
            .as_ref()
            .map_or(g.rim, |s| s.rim)
            .clamp(0., 1.);
        let effective_solid_files = effective_surface
            .as_ref()
            .map_or(g.solid_files, |s| s.solid_files);
        let with = |change: &dyn Fn(&mut glass::Glass)| {
            let mut next = current.clone();
            change(&mut next.glass);
            next
        };
        let on = {
            let mut next = current.clone();
            if effective_on {
                // Explicitly turn off both legacy Glass and any Theme v2 surface.
                next.glass.on = false;
                let has_theme_surface = next
                    .user_theme(dark)
                    .and_then(|t| t.design)
                    .and_then(|d| d.surface)
                    .is_some();
                if has_theme_surface || next.design.as_ref().and_then(|d| d.surface.as_ref()).is_some() {
                    with_design_surface(&mut next, dark, |s| {
                        s.mode = crate::design::style::SurfaceMode::Solid;
                        s.opacity = 1.0;
                        s.tint_top = None;
                        s.tint_bottom = None;
                        s.rim = 0.0;
                        s.solid_files = false;
                    });
                }
            } else {
                next.glass.on = true;
                let surface = surface_from_glass(&next.glass, dark);
                with_design_surface(&mut next, dark, |s| *s = surface);
            }
            next
        };
        let switch = self.toggle_row(
            "glass-on",
            effective_on,
            "Материал окна",
            Some("Окно становится стеклянным или металлическим. Меню и диалоги остаются непрозрачными."),
            move |_, cx| apply_appearance(on.clone(), None, cx),
            cx,
        );
        if !effective_on {
            return v_flex().gap_2().child(switch);
        }

        let mut samples = h_flex().gap_2().flex_wrap();
        for (i, (shown, name, look)) in glass::samples(cx).iter().enumerate() {
            let chosen = *shown == g;
            let shown = shown.clone();
            samples = samples.child(
                v_flex()
                    .id(("glass", i))
                    .w(crate::ui::s(168.))
                    .max_w(relative(0.48))
                    .min_w(crate::ui::s(136.))
                    .role(Role::Button)
                    .aria_label(tr(name))
                    .aria_selected(chosen)
                    .rounded_md()
                    .overflow_hidden()
                    .border_2()
                    .border_color(if chosen { primary } else { border })
                    .when(!chosen, |d| d.hover(move |s| s.border_color(muted)))
                    .cursor_pointer()
                    .child(glass::sample(name, look, cx).w_full())
                    .on_click(cx.listener(move |_, _, window, cx| {
                        let mut next = cx.global::<Appearance>().clone();
                        next.glass = shown.clone();
                        next.glass.on = true;
                        let surf = surface_from_glass(&next.glass, dark);
                        with_design_surface(&mut next, dark, |s| *s = surf);
                        apply_appearance(next, Some(window), cx);
                    })),
            );
        }

        let label = |text: &'static str| div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(text));
        let dirty = self.glass_dirty.clone();
        let slider = move |id: &'static str, value: f32, set: Rc<dyn Fn(&mut Appearance, f32)>, cx: &App| {
            let (slid, released) = (dirty.clone(), dirty.clone());
            crate::ui::slider(
                id,
                value,
                crate::ui::s(260.),
                Rc::new(move |frac, window, cx| {
                    let mut next = cx.try_global::<Appearance>().cloned().unwrap_or_default();
                    set(&mut next, (frac * 100.).round() / 100.);
                    slid.set(true);
                    crate::settings::show_appearance(next, Some(window), cx);
                }),
                Some(Rc::new(move |_, cx| {
                    // Every release over the page comes here.
                    if !released.take() {
                        return;
                    }
                    let shown = cx.try_global::<Appearance>().cloned().unwrap_or_default();
                    crate::settings::save_appearance(&shown);
                })),
                cx,
            )
            .into_any_element()
        };

        let wallpaper_active = g.effective_preset() == "wallpaper"
            || effective_surface
                .as_ref()
                .is_some_and(|s| s.mode == crate::design::style::SurfaceMode::Wallpaper);
        let wallpaper = wallpaper_active.then(|| {
            let blur_value = (g.wallpaper_blur as f32 / 48.0).clamp(0.0, 1.0);
            let set_blur = Rc::new(move |a: &mut Appearance, v: f32| {
                a.glass.wallpaper_blur = (v * 48.0).round().clamp(0.0, 48.0) as u32;
            });
            let sat_value = (g.wallpaper_saturation / 2.5).clamp(0.0, 1.0);
            let set_sat = Rc::new(move |a: &mut Appearance, v: f32| {
                a.glass.wallpaper_saturation = (v * 2.5).clamp(0.0, 2.5);
            });
            let mut section = v_flex()
                .gap_2()
                .child(div().text_xs().text_color(muted).child(tr(
                    "Экспериментально: размытые обои рабочего стола.",
                )))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .items_center()
                        .child(label("Размытие обоев"))
                        .child(slider("wallpaper-blur", blur_value, set_blur, cx))
                        .child(div().text_sm().child(format!("{} px", g.wallpaper_blur))),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .items_center()
                        .child(label("Насыщенность обоев"))
                        .child(slider("wallpaper-saturation", sat_value, set_sat, cx))
                        .child(
                            div()
                                .text_sm()
                                .child(format!("{}%", (g.wallpaper_saturation * 100.).round())),
                        ),
                );
            let mut picker_row = h_flex().flex_wrap().gap_2().items_center().child(
                Button::new("wallpaper-pick")
                    .small()
                    .label(tr("Выбрать картинку…"))
                    .on_click(cx.listener(|_, _, window, cx| {
                        let rx = cx.prompt_for_paths(PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some(tr("Выбрать").into()),
                        });
                        cx.spawn_in(window, async move |this, cx| {
                            let Ok(Ok(Some(paths))) = rx.await else { return };
                            let Some(path) = paths.into_iter().next() else { return };
                            let path = path.to_string_lossy().into_owned();
                            let _ = this.update_in(cx, |_, window, cx| {
                                let mut next =
                                    cx.try_global::<Appearance>().cloned().unwrap_or_default();
                                next.glass.wallpaper_path = Some(path);
                                apply_appearance(next, Some(window), cx);
                            });
                        })
                        .detach();
                    })),
            );
            if g.wallpaper_path.is_some() {
                let reset = {
                    let mut next = current.clone();
                    next.glass.wallpaper_path = None;
                    next
                };
                picker_row = picker_row.child(
                    Button::new("wallpaper-system")
                        .small()
                        .ghost()
                        .label(tr("Системные обои"))
                        .on_click(cx.listener(move |_, _, window, cx| {
                            apply_appearance(reset.clone(), Some(window), cx)
                        })),
                );
            }
            section = section.child(picker_row);
            let loading = crate::wallpaper::is_loading(cx);
            let err = crate::wallpaper::current_error(cx);
            section
                .when(loading, |d| {
                    d.child(div().text_xs().text_color(muted).child(tr("Загрузка обоев…")))
                })
                .when_some(err, |d, e| {
                    d.child(div().text_xs().text_color(danger).child(crate::i18n::say(&e)))
                })
        });

        let opacity = (!glass::is_metal(g.effective_preset())).then(|| {
            let (real, wanted, warning_ratio) = glass::look(cx).map_or((1., 1., None), |l| {
                (
                    l.opacity,
                    l.requested_opacity,
                    l.contrast_warning.then_some(l.min_contrast),
                )
            });
            let reset = {
                let mut next = current.clone();
                next.glass.opacity = None;
                with_design_surface(&mut next, dark, |s| {
                    s.opacity = crate::design::style::DesignSurface::default().opacity;
                });
                next
            };
            let set_opacity = Rc::new(move |a: &mut Appearance, v: f32| {
                a.glass.opacity = Some(v);
                with_design_surface(a, dark, |s| s.opacity = v);
            });
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .items_center()
                        .child(label("Непрозрачность"))
                        .child(slider("glass-opacity", wanted, set_opacity, cx))
                        .child(div().text_sm().child(format!("{}%", (wanted * 100.).round())))
                        .when(g.opacity.is_some(), |d| {
                            d.child(Button::new("glass-opacity-reset").xsmall().ghost().label(tr("Сбросить")).on_click(
                                cx.listener(move |_, _, window, cx| apply_appearance(reset.clone(), Some(window), cx)),
                            ))
                        }),
                )
                .when_some(warning_ratio, |d, ratio| {
                    let protect = {
                        let mut next = current.clone();
                        next.glass.contrast_policy = ContrastPolicy::Protect;
                        with_design_surface(&mut next, dark, |s| s.contrast_policy = ContrastPolicy::Protect);
                        next
                    };
                    d.child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(warning)
                                    .child(trf(
                                        "Контраст текста может быть ниже нормы ({}:1)",
                                        &[&format!("{ratio:.1}")],
                                    )),
                            )
                            .child(
                                Button::new("glass-opacity-protect")
                                    .xsmall()
                                    .ghost()
                                    .label(tr("Включить защиту"))
                                    .on_click(cx.listener(move |_, _, window, cx| {
                                        apply_appearance(protect.clone(), Some(window), cx)
                                    })),
                            ),
                    )
                })
                .when(real > wanted + 0.005, |d| {
                    d.child(div().text_xs().text_color(muted).child(trf(
                        "Для читаемости текста непрозрачность повышена до {}%.",
                        &[&(real * 100.).round().to_string()],
                    )))
                })
        });

        let mut policy_row = h_flex().gap_1().flex_wrap();
        for (i, label_text) in ["Предупреждать", "Защищать", "Высокий контраст"]
            .into_iter()
            .enumerate()
        {
            let choice = i;
            let next = {
                let mut next = current.clone();
                next.glass.contrast_policy = policy_at(choice);
                with_design_surface(&mut next, dark, move |s| {
                    s.contrast_policy = policy_at(choice)
                });
                next
            };
            let selected = matches!(
                (i, &effective_policy),
                (0, ContrastPolicy::Warn)
                    | (1, ContrastPolicy::Protect)
                    | (2, ContrastPolicy::HighContrast)
            );
            policy_row = policy_row.child(
                Button::new(("glass-policy", i))
                    .small()
                    .label(tr(label_text))
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        let policy_section = v_flex()
            .gap_1()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child(label("Контраст текста"))
                    .child(policy_row),
            )
            .child(div().text_xs().text_color(muted).child(tr(
                "Предупреждать — ползунок остаётся как есть, низкий контраст показывается предупреждением. Защищать — непрозрачность сама поднимается до читаемой. Высокий контраст — сплошной фон окна.",
            )));

        let rim = effective_rim;
        let set_rim = Rc::new(move |a: &mut Appearance, v: f32| {
            let v = v.clamp(0., 1.);
            a.glass.rim = v;
            with_design_surface(a, dark, |s| s.rim = v);
        });
        let rim_row = h_flex()
            .flex_wrap()
            .gap_3()
            .items_center()
            .child(label("Верхний блик"))
            .child(slider("glass-rim", rim, set_rim, cx))
            .child(div().text_sm().child(format!("{}%", (rim * 100.).round())));

        let own = (g.preset == "custom").then(|| {
            let state = self.picker(
                "glass",
                crate::themes::parse(&g.tint).unwrap_or(primary),
                window,
                cx,
            );
            let blur = with(&|g| g.blur = !g.blur);
            let set_shine = Rc::new(move |a: &mut Appearance, v: f32| a.glass.shine = v);
            v_flex()
                .gap_2()
                .child(h_flex().gap_3().items_center().child(label("Цвет")).child(ColorPicker::new(&state)))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .items_center()
                        .child(label("Блик"))
                        .child(slider("glass-shine", g.shine, set_shine, cx))
                        .child(div().text_sm().child(format!("{}%", (g.shine * 100.).round()))),
                )
                .child(self.toggle_row(
                    "glass-blur",
                    g.blur,
                    "Размывать то, что за окном",
                    None,
                    move |_, cx| apply_appearance(blur.clone(), None, cx),
                    cx,
                ))
        });

        let solid = {
            let mut next = current.clone();
            let value = !effective_solid_files;
            next.glass.solid_files = value;
            with_design_surface(&mut next, dark, |s| s.solid_files = value);
            next
        };
        v_flex()
            .gap_3()
            .child(switch)
            .child(samples)
            .children(wallpaper)
            .children(opacity)
            .child(policy_section)
            .child(rim_row)
            .children(own)
            .child(self.toggle_row(
                "glass-solid",
                effective_solid_files,
                "Список файлов на сплошном фоне",
                None,
                move |_, cx| apply_appearance(solid.clone(), None, cx),
                cx,
            ))
            .when(cfg!(target_os = "linux") && glass::behind(cx) == WindowBackgroundAppearance::Blurred, |d| {
                d.child(div().text_xs().text_color(muted).child(tr(
                    "Размытие делает рабочий стол: оно есть в KDE Plasma. Там, где его нет, стекло просто прозрачное.",
                )))
            })
    }

    /// Export, import, and settings next to the program.
    fn render_transfer(&self, cx: &mut Context<Self>) -> Div {
        use crate::settings_file::{self, Portable};
        let muted = cx.theme().muted_foreground;
        let export = cx.listener(|_, _: &ClickEvent, _, cx| {
            let dir = dirs::document_dir().or_else(dirs::home_dir).unwrap_or_default();
            let rx = cx.prompt_for_new_path(&dir, Some(&settings_file::suggested_name()));
            cx.spawn(async move |this, cx| {
                let Ok(Ok(Some(to))) = rx.await else { return };
                let result = cx.background_spawn(async move { settings_file::export(&to).map(|_| to) }).await;
                let _ = this.update(cx, |this, cx| {
                    this.transfer_note = Some(match result {
                        Ok(p) => trf("Сохранено: {}", &[&p.display()]).into(),
                        Err(e) => trf("Не удалось сохранить: {}", &[&crate::i18n::say(&e)]).into(),
                    });
                    cx.notify();
                });
            })
            .detach();
        });
        let import = cx.listener(|_, _: &ClickEvent, window, cx| {
            let rx = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(tr("Выбрать").into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                let Ok(Ok(Some(paths))) = rx.await else { return };
                let Some(from) = paths.into_iter().next() else { return };
                let read = cx.background_spawn(async move { settings_file::read(&from) }).await;
                let _ = this.update_in(cx, |this, window, cx| match read {
                    Ok(incoming) => this.ask_import(incoming, window, cx),
                    Err(e) => {
                        this.transfer_note = Some(crate::i18n::say(&e).into());
                        cx.notify();
                    }
                });
            })
            .detach();
        });
        let state = self.portable;
        let hint = match state {
            Portable::On | Portable::Off => "Настройки лежат рядом с программой и переезжают вместе с ней, например на флешке. Пароли облаков на другом компьютере придётся ввести снова.",
            Portable::Fixed => "Папка настроек задана снаружи: переменной FOLDERFOX_CONFIG_DIR или папкой рядом с программой.",
            Portable::Unavailable => "Недоступно: в папку программы нельзя записывать.",
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(Button::new("settings-export").small().label(tr("Экспорт в файл…")).on_click(export))
                    .child(Button::new("settings-import").small().label(tr("Импорт из файла…")).on_click(import)),
            )
            .child(div().text_xs().text_color(muted).child(tr(
                "В файл входят настройки, темы, клавиши, метки и свои действия. Облака, серверы, пароли и открытые вкладки не входят.",
            )))
            .when_some(self.transfer_note.clone(), |d, note| d.child(div().text_xs().child(note)))
            .when(self.import_ready, |d| {
                d.child(h_flex().child(
                    Button::new("settings-restart").small().primary().label(tr("Перезапустить сейчас")).on_click(
                        cx.listener(|this, _, window, cx| {
                            if let Some(note) = restart_blocked_note(crate::has_active_jobs()) {
                                this.transfer_note = Some(note.into());
                                gpui_kit::component::WindowExt::push_notification(window, note.to_string(), cx);
                                cx.notify();
                                return;
                            }
                            if let Err(e) = settings_file::restart(cx) {
                                this.transfer_note = Some(crate::i18n::say(&e).into());
                                cx.notify();
                            }
                        }),
                    ),
                ))
            })
            .child(self.toggle_row(
                "portable-mode",
                matches!(state, Portable::On | Portable::Fixed),
                "Портативный режим",
                Some(hint),
                move |this, cx| {
                    if !matches!(state, Portable::On | Portable::Off) {
                        return;
                    }
                    let result = settings_file::set_portable(state == Portable::Off);
                    this.portable = settings_file::portable();
                    this.transfer_note = result.err().map(SharedString::from);
                    cx.notify();
                },
                cx,
            ))
    }

    /// Own actions run programs, so an import never happens unasked.
    fn ask_import(&mut self, incoming: crate::settings_file::Incoming, window: &mut Window, cx: &mut Context<Self>) {
        use crate::ui::CenteredDialog as _;
        use gpui_kit::component::WindowExt as _;
        let view = cx.entity().downgrade();
        let incoming = Arc::new(incoming);
        let submitted = Rc::new(std::cell::Cell::new(false));
        let submit: Rc<dyn Fn(&mut Window, &mut App)> = {
            let (view, incoming, submitted) = (view.clone(), incoming.clone(), submitted.clone());
            Rc::new(move |window, cx| {
                if submitted.replace(true) {
                    return;
                }
                let (view, taken) = (view.clone(), incoming.clone());
                window.close_dialog(cx);
                cx.spawn(async move |cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move { crate::settings_file::stage(&taken) })
                        .await;
                    let _ = view.update(cx, |this, cx| {
                        this.import_ready = result.is_ok();
                        this.transfer_note = Some(match &result {
                            Ok(()) => tr("Готово: применится при следующем запуске.").into(),
                            Err(e) => e.clone().into(),
                        });
                        cx.notify();
                    });
                })
                .detach();
            })
        };
        window.open_centered(cx, move |dialog, _, _| {
            let submit_ok = submit.clone();
            let submit_btn = submit.clone();
            dialog
                .title(tr("Заменить настройки?"))
                .w(crate::ui::s(460.))
                .on_ok(move |_, window, cx| {
                    submit_ok(window, cx);
                    false
                })
                .child(
                    v_flex()
                        .gap_2()
                        .child(tr("Настройки из файла вступят в силу при следующем запуске. Нынешние сохранятся в папке настроек."))
                        .when(incoming.actions > 0, |d| {
                            d.child(trf(
                                "В файле есть команды, которые запускают программы: {} (свои действия, кнопки панели инструментов, терминал, редактор). Берите такой файл только у тех, кому доверяете.",
                                &[&incoming.actions],
                            ))
                        }),
                )
                .footer(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("import-no")
                                .small()
                                .label(tr("Отмена"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("import-yes").small().primary().label(tr("Заменить")).on_click(
                            move |_, window, cx| {
                                submit_btn(window, cx);
                            },
                        )),
                )
        });
    }

    /// "Report a problem": makes the zip and shows where it is.
    fn render_report(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let on = General::get(cx).keep_log;
        let make = cx.listener(|_, _: &ClickEvent, _, cx| {
            cx.spawn(async move |this, cx| {
                let made = cx.background_spawn(async { crate::report::make() }).await;
                let _ = this.update(cx, |this, cx| {
                    this.report = Some(made);
                    cx.notify();
                });
            })
            .detach();
        });
        v_flex()
            .gap_2()
            .child(div().text_sm().child(tr(
                "Отчёт — архив в «Загрузках»: версия, система, короткий журнал и настройки. Имена файлов, адреса и логины из него убраны. Сам он никуда не отправляется: посмотрите, что внутри, и приложите к описанию на GitHub.",
            )))
            .child(
                h_flex()
                    .gap_2()
                    .child(Button::new("report-make").small().label(tr("Собрать отчёт")).on_click(make))
                    .child(Button::new("report-issue").small().ghost().label(tr("Описать проблему на GitHub")).on_click(
                        |_, _, _| {
                            let _ = crate::ops::open(std::path::Path::new(&format!("{}/issues/new", crate::about::REPO)));
                        },
                    )),
            )
            .when_some(self.report.as_ref(), |d, made| match made {
                Ok(path) => {
                    let dir = path.parent().map(std::path::Path::to_path_buf);
                    d.child(
                        h_flex()
                            .gap_2()
                            .child(div().text_xs().child(trf("Сохранено: {}", &[&path.display()])))
                            .child(Button::new("report-show").xsmall().ghost().label(tr("Показать в папке")).on_click(
                                cx.listener(move |this, _, window, cx| this.open_folder(dir.clone(), window, cx)),
                            )),
                    )
                }
                Err(e) => d.child(div().text_xs().text_color(muted).child(trf("Не удалось сохранить: {}", &[e]))),
            })
            .child(self.toggle_row(
                "keep-log",
                on,
                "Вести журнал для отчётов",
                Some("Последние операции и ошибки хранятся в памяти, сбои — в файле на этом компьютере."),
                |_, cx| {
                    let mut g = General::get(cx);
                    g.keep_log = !g.keep_log;
                    set_general(g, cx);
                },
                cx,
            ))
    }

    /// Animations and smooth scrolling.
    fn render_motion(&self, cx: &mut Context<Self>) -> Div {
        let general = General::get(cx);
        let mut modes = h_flex().flex_wrap().gap_1();
        for (i, (key, label)) in
            [("system", tr("Как в системе")), ("on", tr("Включены")), ("off", tr("Выключены"))].into_iter().enumerate()
        {
            let on = general.motion == key || (key == "system" && !matches!(general.motion.as_str(), "on" | "off"));
            let next = General { motion: key.into(), ..general.clone() };
            modes = modes.child(
                Button::new(("motion", i))
                    .small()
                    .label(label)
                    .selected(on)
                    .on_click(cx.listener(move |_, _, _, cx| set_general(next.clone(), cx))),
            );
        }
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr("Анимации")))
                    .child(modes),
            )
            .child(self.toggle_row(
                "smooth-scroll",
                general.smooth_scroll,
                "Плавная прокрутка колесом",
                Some("Тачпад прокручивает плавно всегда."),
                |_, cx| {
                    let mut g = General::get(cx);
                    g.smooth_scroll = !g.smooth_scroll;
                    set_general(g, cx);
                },
                cx,
            ))
    }

    fn reset_btn(
        &self,
        id: &'static str,
        restore: impl Fn(&mut General, &General) + 'static,
        cx: &Context<Self>,
    ) -> Button {
        Button::new(SharedString::from(format!("reset-{id}")))
            .ghost()
            .small()
            .label("↺")
            .named_tooltip(tr("Сбросить по умолчанию"))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                let mut general = General::get(cx);
                restore(&mut general, &this.defaults);
                set_general(general, cx);
            }))
    }

    // Only rows backed by General can be restored via set_general.
    fn toggle_field(id: &str) -> Option<fn(&mut General) -> &mut bool> {
        Some(match id {
            "show-extensions" => |g| &mut g.show_extensions,
            "cut-names-in-middle" => |g| &mut g.cut_names_in_middle,
            "empty-hints" => |g| &mut g.empty_hints,
            "show-hidden" => |g| &mut g.show_hidden,
            "show-parent-row" => |g| &mut g.show_parent_row,
            "show-system" => |g| &mut g.show_system,
            "localized-names" => |g| &mut g.localized_names,
            "show-link-targets" => |g| &mut g.show_link_targets,
            "folder-sizes" => |g| &mut g.folder_sizes,
            "compact-columns" => |g| &mut g.columns.compact,
            "adaptive-view" => |g| &mut g.adaptive_view,
            "ui-hover-cards" => |g| &mut g.ui.hover_cards,
            "mouse-gestures" => |g| &mut g.mouse_gestures,
            "list-scrollbar" => |g| &mut g.list_scrollbar,
            "middle-autoscroll" => |g| &mut g.middle_autoscroll,
            "smooth-scroll" => |g| &mut g.smooth_scroll,
            "smooth-zoom" => |g| &mut g.smooth_zoom,
            "clipboard-uri-list" => |g| &mut g.clipboard_files,
            "size-in-kb" => |g| &mut g.size_in_kb,
            "sanitize-rename" => |g| &mut g.sanitize_rename,
            "keep-in-tray" => |g| &mut g.keep_in_tray,
            "catch-explorer" => |g| &mut g.catch_explorer,
            "fast-recycle" => |g| &mut g.fast_recycle,
            "disk-queue" => |g| &mut g.disk_queue_enabled,
            "auto-update" => |g| &mut g.auto_update,
            "show-whats-new" => |g| &mut g.show_whats_new,
            "feat-clouds" => |g| &mut g.ui.feat_clouds,
            _ => return None,
        })
    }

    fn toggle_row(
        &self,
        id: &'static str,
        checked: bool,
        label: &'static str,
        hint: Option<&'static str>,
        on_toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (accent, muted) = (theme.accent, theme.muted_foreground);
        let row = h_flex()
            .id(id)
            .gap_3()
            // The highlight reaches past the text edge of the card.
            .mx_neg_2()
            .px_2()
            .py_1p5()
            .rounded_md()
            .items_start()
            .cursor_pointer()
            .hover(move |d| d.bg(accent))
            .child(
                div().pt(crate::ui::s(2.)).child(
                    Checkbox::new(SharedString::from(format!("{id}-box")))
                        .accessibility_label(tr(label))
                        .checked(checked),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(tr(label)))
                    .when_some(hint, |d, h| d.child(div().text_xs().text_color(muted).child(tr(h)))),
            )
            .when_some(Self::toggle_field(id), |row, field| {
                let default = *field(&mut self.defaults.clone());
                row.when(checked != default, |row| {
                    row.child(self.reset_btn(id, move |g, _| *field(g) = default, cx))
                })
            })
            .on_click(cx.listener(move |this, _, _, cx| on_toggle(this, cx)))
            .into_any_element();
        if self.found.borrow().is_some() && self.query_matches(label, hint) {
            if let Some(found) = self.found.borrow_mut().as_mut() {
                found.push((self.found_tab.get(), row));
            }
            return div().into_any_element();
        }
        row
    }

    /// ffmpeg path and quality presets of "Convert to".
    fn render_convert_body(&mut self, cx: &mut Context<Self>) -> Div {
        use crate::convert::ConvertConfig;
        let cfg = General::get(cx).convert;
        let muted = cx.theme().muted_foreground;
        let found = crate::convert::ffmpeg_path(&cfg);
        let status = match &found {
            Some(p) => trf("ffmpeg: {}", &[&p.display()]),
            None => tr("ffmpeg не найден — аудио и видео конвертироваться не будут. Его можно получить на странице «Программы» или указать путь.").to_string(),
        };
        fn row(
            id: &'static str,
            label: &'static str,
            options: Vec<(u32, String)>,
            current: u32,
            set: fn(&mut ConvertConfig, u32),
            cx: &mut Context<SettingsView>,
        ) -> Div {
            let mut r = h_flex().gap_1().flex_wrap().items_center().child(
                div().text_sm().w(crate::ui::s(170.)).flex_shrink_0().child(tr(label)),
            );
            for (i, (value, text)) in options.into_iter().enumerate() {
                r = r.child(
                    Button::new((id, i))
                        .small()
                        .label(text)
                        .selected(value == current)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let mut g = General::get(cx);
                            set(&mut g.convert, value);
                            set_general(g, cx);
                        })),
                );
            }
            r
        }
        v_flex()
            .gap_2()
            .child(Input::new(&self.ffmpeg_input).small())
            .child(div().text_xs().text_color(muted).child(status))
            .child(row(
                "cv-crf",
                "Качество видео",
                vec![(18, tr("Высокое").into()), (23, tr("Среднее").into()), (28, tr("Компактное").into())],
                u32::from(cfg.video_crf),
                |c, v| c.video_crf = v as u8,
                cx,
            ))
            .child(row(
                "cv-height",
                "Макс. высота видео",
                vec![(0, tr("Как в оригинале").into()), (2160, "2160p".into()), (1080, "1080p".into()), (720, "720p".into()), (480, "480p".into())],
                cfg.max_height,
                |c, v| c.max_height = v,
                cx,
            ))
            .child(row(
                "cv-abr",
                "Битрейт звука",
                [128, 192, 256, 320].into_iter().map(|k| (k, trf("{} кбит/с", &[&k]))).collect(),
                cfg.audio_kbps,
                |c, v| c.audio_kbps = v,
                cx,
            ))
            .child(row(
                "cv-gifw",
                "Ширина GIF",
                [320, 480, 640, 800].into_iter().map(|w| (w, trf("{} пикс.", &[&w]))).collect(),
                cfg.gif_width,
                |c, v| c.gif_width = v,
                cx,
            ))
            .child(row(
                "cv-giffps",
                "Кадров в секунду GIF",
                [10, 12, 15, 24].into_iter().map(|f| (f, f.to_string())).collect(),
                cfg.gif_fps,
                |c, v| c.gif_fps = v,
                cx,
            ))
            .child(div().text_xs().text_color(muted).child(tr(
                "Документы, таблицы и изображения конвертируются встроенными библиотеками. Результат сохраняется рядом с исходником; существующие файлы не перезаписываются.",
            )))
    }

    fn render_system_section(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let general = General::get(cx);
        let muted = cx.theme().muted_foreground;

        let tray_body = v_flex().child(self.toggle_row(
            "keep-in-tray",
            general.keep_in_tray,
            "Фоновый режим в трее (быстрый старт)",
            Some("При закрытии окна освобождает кэши и рабочий набор ОЗУ."),
            |_, cx| {
                let mut g = General::get(cx);
                g.keep_in_tray = !g.keep_in_tray;
                set_general(g, cx);
            },
            cx,
        ));

        let win_card = if cfg!(windows) {
            let catch_on = general.catch_explorer;
            let open_in_on = crate::defaultfm::is_open_in_menu();
            #[cfg(windows)]
            let dlg_on = folderfox_win::dialog_reg::is_enabled();
            #[cfg(not(windows))]
            let dlg_on = false;
            let body = v_flex()
                .gap_2()
                .child(self.toggle_row(
                    "win-open-in-menu",
                    open_in_on,
                    "Пункт «Открыть в FolderFox» в ПКМ Проводника",
                    None,
                    move |this, cx| {
                        let res = crate::defaultfm::set_open_in_menu(!open_in_on);
                        this.default_note = Some(match res {
                            Ok(()) => tr("Пункт меню Проводника обновлён.").into(),
                            Err(e) => trf("Ошибка: {}", &[&crate::i18n::say(&e)]).into(),
                        });
                        cx.notify();
                    },
                    cx,
                ))
                .child(self.toggle_row(
                    "catch-explorer",
                    catch_on,
                    "Перехватывать новые окна Проводника",
                    None,
                    |_, cx| {
                        let mut g = General::get(cx);
                        g.catch_explorer = !g.catch_explorer;
                        set_general(g, cx);
                    },
                    cx,
                ))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .pt_1()
                        .child(div().text_xs().text_color(muted).child(if dlg_on {
                            tr("Диалоги Открыть/Сохранить: FolderFox активен")
                        } else {
                            tr("Диалоги Открыть/Сохранить: стандартные Windows")
                        }))
                        .child(
                            Button::new("win-dlg-toggle")
                                .small()
                                .label(if dlg_on {
                                    tr("Отключить диалоги FolderFox")
                                } else {
                                    tr("Заменить диалоги Открыть/Сохранить")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    #[cfg(windows)]
                                    {
                                        let res = if folderfox_win::dialog_reg::is_enabled() {
                                            folderfox_win::dialog_reg::disable()
                                        } else {
                                            std::env::current_exe()
                                                .map_err(|e| e.to_string())
                                                .and_then(|exe| folderfox_win::dialog_reg::enable(&exe))
                                        };
                                        this.default_note = Some(match res {
                                            Ok(()) => tr("Настройка системных диалогов обновлена.").into(),
                                            Err(e) => trf("Ошибка: {}", &[&crate::i18n::say(&e)]).into(),
                                        });
                                        cx.notify();
                                    }
                                    #[cfg(not(windows))]
                                    let _ = (this, cx);
                                })),
                        ),
                );
            Some(self.settings_card("Интеграция с Windows", body, cx))
        } else {
            None
        };

        let fm_body = v_flex().child(self.render_default_fm(cx));

        let mut ops_body = v_flex().gap_2();
        if cfg!(windows) {
            ops_body = ops_body.child(self.toggle_row(
                "fast-recycle",
                general.fast_recycle,
                "Быстрое удаление в корзину ($Recycle.Bin)",
                Some("Мгновенное перемещение локальных файлов напрямую в $Recycle.Bin с автооткатом на системный Shell для сети и OneDrive."),
                |_, cx| {
                    let mut g = General::get(cx);
                    g.fast_recycle = !g.fast_recycle;
                    set_general(g, cx);
                },
                cx,
            ));
        }
        ops_body = ops_body.child(self.toggle_row(
            "disk-queue",
            general.disk_queue_enabled,
            "Очередь операций по дискам",
            Some("Выстраивает параллельные копирования на один физический диск в очередь, а на разные диски запускает одновременно."),
            |_, cx| {
                let mut g = General::get(cx);
                g.disk_queue_enabled = !g.disk_queue_enabled;
                set_general(g, cx);
            },
            cx,
        ));
        if general.disk_queue_enabled {
            let mut slots = h_flex()
                .gap_1p5()
                .items_center()
                .child(div().text_xs().text_color(muted).child(tr("Одновременных операций на один диск:")));
            for n in [1usize, 2, 4] {
                let next = General { disk_queue_max_per_disk: n, ..general.clone() };
                slots = slots.child(
                    Button::new(("disk-queue-max", n))
                        .xsmall()
                        .label(n.to_string())
                        .selected(general.disk_queue_max_per_disk == n)
                        .on_click(cx.listener(move |_, _, _, cx| set_general(next.clone(), cx))),
                );
            }
            if general.disk_queue_max_per_disk != self.defaults.disk_queue_max_per_disk {
                slots = slots.child(self.reset_btn("disk-queue-max", |g, defaults| {
                    g.disk_queue_max_per_disk = defaults.disk_queue_max_per_disk;
                }, cx));
            }
            ops_body = ops_body.child(slots);
        }

        let updates_body = v_flex()
            .gap_2()
            .child(self.toggle_row(
                "auto-update",
                general.auto_update,
                "Тихие фоновые обновления",
                Some("Проверка цифровой подписи, автооткат, если новая версия не запустилась; пауза во время копирования и на лимитном интернете. Работает в Windows, для tar.gz и AppImage в доступной для записи папке."),
                |_, cx| {
                    let mut g = General::get(cx);
                    g.auto_update = !g.auto_update;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "show-whats-new",
                general.show_whats_new,
                "Показывать «Что нового» после обновления",
                None,
                |_, cx| {
                    let mut g = General::get(cx);
                    g.show_whats_new = !g.show_whats_new;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(
                div().w(crate::ui::s(340.)).child(Input::new(&self.mirror_input).small()),
            )
            .child(crate::updater_ui::controls(cx));

        let tools_body = h_flex()
            .gap_2()
            .child(Button::new("open-speedtest").small().label(tr("Тест скорости диска/сети…")).on_click(
                cx.listener(|_, _, window, cx| {
                    crate::speedtest::open(window, cx);
                }),
            ))
            .child(Button::new("open-config-dir").small().ghost().label(tr("Папка настроек")).on_click(
                cx.listener(|this, _, window, cx| {
                    this.open_folder(crate::util::config_dir(), window, cx);
                }),
            ));

        v_flex()
            .gap_4()
            .child(self.settings_card("Файловые операции и очередь дисков", ops_body, cx))
            .child(self.settings_card("Обновления", updates_body, cx))
            .child(self.settings_card("Перенос настроек", self.render_transfer(cx), cx))
            .child(self.settings_card("Фоновый режим", tray_body, cx))
            .children(win_card)
            .child(self.settings_card("Файловый менеджер по умолчанию", fm_body, cx))
            .child(self.settings_card("Диагностика", tools_body, cx))
            .child(self.related(
                &[(Page::Workspace, "своё или системное меню"), (Page::About, "версия и отчёт о проблеме")],
                cx,
            ))
    }

    fn render_search_section(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let general = General::get(cx);
        let muted = cx.theme().muted_foreground;
        let index = if cfg!(windows) { "Everything" } else { "locate" };
        let mut row = h_flex().gap_1().flex_wrap();
        for (i, (key, label)) in [
            ("auto", tr("Индекс, иначе fzf или обход")),
            ("folderfox", tr("Индекс FolderFox")),
            ("index", index),
            ("fzf", "fzf"),
            ("builtin", tr("Обход текущей папки")),
        ]
        .into_iter()
        .enumerate()
        {
            let next = General { search: key.into(), ..general.clone() };
            row = row.child(
                Button::new(("search-engine", i))
                    .small()
                    .label(label)
                    .selected(general.search == key)
                    .on_click(cx.listener(move |_, _, _, cx| set_general(next.clone(), cx))),
            );
        }
        if general.search != self.defaults.search {
            row = row.child(self.reset_btn("search-engine", |g, defaults| g.search.clone_from(&defaults.search), cx));
        }
        let engine_body = v_flex()
            .gap_2()
            .child(row)
            .child(div().text_xs().text_color(muted).child(
                tr("«Авто»: сначала индекс FolderFox (если построен), затем Everything (Windows) или locate (Linux), иначе fzf или обход папки."),
            ));
        let idx_body = v_flex().child(self.render_index(cx));
        let drives_empty = self.index_drives.is_empty();
        let drives = self.settings_card("Диски в индексе", self.render_index_drives(cx), cx);

        v_flex()
            .gap_4()
            .child(self.settings_card("Поиск по диску (Ctrl+E)", engine_body, cx))
            .child(self.settings_card("Индекс FolderFox (встроенный аналог Everything)", idx_body, cx))
            .when(!drives_empty, |d| d.child(drives))
    }

    /// Refreshes cached `index::status()` / `index::config()` / `mft_build::state()` asynchronously.
    fn refresh_index_state(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (st, cfg, mft) = cx
                .background_spawn(async {
                    (crate::index::status(), crate::index::config(), crate::mft_build::state())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.index_status = Some(st);
                this.index_config = Some(cfg);
                this.mft_status = Some(mft);
                cx.notify();
            });
        })
        .detach();
    }

    /// Polls the index status while a build (own or the elevated MFT one) runs.
    fn poll_index_briefly(&mut self, cx: &mut Context<Self>) {
        self._index_poll = Some(cx.spawn(async move |this, cx| {
            for _ in 0..30 {
                cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                let (st, cfg, mft) = cx
                    .background_spawn(async {
                        (crate::index::status(), crate::index::config(), crate::mft_build::state())
                    })
                    .await;
                let keep_waiting = st.building.is_some() || mft.running;
                if this
                    .update(cx, |this, cx| {
                        this.index_status = Some(st);
                        this.index_config = Some(cfg);
                        this.mft_status = Some(mft);
                        cx.notify();
                        if !keep_waiting {
                            this._index_poll = None;
                        }
                    })
                    .is_err()
                    || !keep_waiting
                {
                    break;
                }
            }
            let _ = this.update(cx, |this, _| {
                this._index_poll = None;
            });
        }));
    }

    /// "Индекс FolderFox": status, live tracking, build buttons, exclusions.
    /// A switch per drive. Leaving one out takes its files out of the index.
    fn render_index_drives(&self, cx: &mut Context<Self>) -> Div {
        let excluded = self.index_config.clone().unwrap_or_default().excluded;
        let busy = crate::index::is_building();
        let muted = cx.theme().muted_foreground;
        let mut list = v_flex().gap_0p5().child(div().text_xs().text_color(muted).child(tr(
            "Выключите диски, на которых не нужен поиск: индекс станет меньше и обновляться будет быстрее.",
        )));
        for (i, (path, label)) in self.index_drives.iter().enumerate() {
            let on = !excluded.iter().any(|e| crate::util::path_eq(e, path));
            let dir = path.clone();
            list = list.child(
                h_flex()
                    .id(("index-drive", i))
                    .gap_3()
                    .py_1()
                    .cursor_pointer()
                    .child(Checkbox::new(("index-drive-box", i)).checked(on).disabled(busy))
                    .child(div().text_sm().child(label.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if crate::index::is_building() {
                            return;
                        }
                        if let Err(e) = crate::index::set_excluded(&dir, on) {
                            gpui_kit::component::WindowExt::push_notification(window, crate::i18n::say(&e), cx);
                        }
                        this.refresh_index_state(cx);
                        this.poll_index_briefly(cx);
                    })),
            );
        }
        list
    }

    fn render_index(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let primary = cx.theme().primary;
        let st = self.index_status.clone().unwrap_or_default();
        let cfg = self.index_config.clone().unwrap_or_default();
        let mft = self.mft_status.clone().unwrap_or_default();
        // Redraw twice a second while a build runs.
        if (st.building.is_some() || mft.running) && self._index_poll.is_none() {
            self.poll_index_briefly(cx);
        }
        let line = match (&st.building, st.records) {
            (Some(n), _) => trf("Строится… найдено путей: {}", &[&n]),
            (None, Some(n)) => trf(
                "Путей: {} · на диске {} · построен {}",
                &[&n, &crate::fs::format_size(st.bytes), &crate::fs::format_time(st.built)],
            ),
            (None, None) => tr("Индекс не построен").to_string(),
        };
        let live_line = if st.watched > 0 {
            if cfg!(windows) {
                trf("Изменения отслеживаются: дисков {}", &[&st.watched])
            } else {
                trf("Изменения отслеживаются: папок {}", &[&st.watched])
            }
        } else {
            tr("Изменения не отслеживаются").to_string()
        };
        let changed_line = (st.changed_dirs > 0).then(|| {
            trf("С момента постройки изменилось папок: {} (записей в них: {})", &[&st.changed_dirs, &st.changed_entries])
        });
        let building = st.building.is_some();
        let report = |r: Result<(), String>, window: &mut Window, cx: &mut App| {
            if let Err(e) = r {
                gpui_kit::component::WindowExt::push_notification(window, crate::i18n::say(&e), cx);
            }
        };
        let mut excluded = v_flex().gap_0p5();
        let has_excluded = !cfg.excluded.is_empty();
        let drives = &self.index_drives;
        let folders = cfg.excluded.into_iter().filter(|e| !drives.iter().any(|d| crate::util::path_eq(&d.0, e)));
        for (i, dir) in folders.enumerate() {
            excluded = excluded.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_xs().child(dir.display().to_string()))
                    .child(Button::new(("index-include", i)).xsmall().ghost().label(tr("Вернуть")).on_click(
                        cx.listener(move |this, _, window, cx| {
                            report(crate::index::set_excluded(&dir, false), window, cx);
                            this.refresh_index_state(cx);
                        }),
                    )),
            );
        }

        let building = building || mft.running;

        v_flex()
            .gap_2()
            .child(div().text_xs().text_color(muted).child(line))
            .child(div().text_xs().text_color(if st.watched > 0 { primary } else { muted }).child(live_line))
            .when_some(changed_line, |d, l| d.child(div().text_xs().text_color(muted).child(l)))
            .when(st.watch_limit, |d| {
                d.child(div().text_xs().text_color(cx.theme().warning).child(tr(
                    "Достигнут лимит inotify: часть папок не отслеживается сразу, их изменения подхватываются раз в 30 минут. Лимит поднимается через sysctl fs.inotify.max_user_watches или переменную FOLDERFOX_MAX_INOTIFY_WATCHES.",
                )))
            })
            .when(mft.running, |d| d.child(div().text_xs().text_color(primary).child(tr("Индекс строится через MFT…"))))
            .when_some(mft.error, |d, e| {
                d.child(div().text_xs().text_color(cx.theme().danger).child(trf("Постройка через MFT не удалась: {}", &[&crate::i18n::say(&e)])))
            })
            .when_some(st.error, |d, e| d.child(div().text_xs().text_color(cx.theme().danger).child(crate::i18n::say(&e))))
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("index-build")
                            .small()
                            .label(if st.records.is_some() { tr("Обновить индекс") } else { tr("Построить индекс") })
                            .disabled(building)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                report(crate::index::rebuild_all(), window, cx);
                                this.poll_index_briefly(cx);
                            })),
                    )
                    .when(cfg!(windows), |r| {
                        r.child(
                            Button::new("index-mft")
                                .small()
                                .label(tr("Быстро через MFT (UAC)"))
                                .disabled(building)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    report(crate::mft_build::start_elevated(), window, cx);
                                    this.poll_index_briefly(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("index-reset")
                            .small()
                            .label(tr("Сбросить индекс"))
                            .disabled(building || st.records.is_none())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                report(crate::index::reset(), window, cx);
                                this.refresh_index_state(cx);
                            })),
                    ),
            )
            .child(div().text_xs().text_color(muted).child(tr(
                "Индекс лежит на диске и почти не занимает память. Пока FolderFox запущен, новые, удалённые и переименованные файлы попадают в поиск за долю секунды; то, что изменилось, пока он был закрыт, подхватывается при запуске (на Windows — из журнала NTFS). «Быстро через MFT» один раз строит индекс за секунды с правами администратора и сразу завершается. Папку можно исключить в её «Свойствах» (Alt+Enter).",
            )))
            .when(has_excluded, |d| {
                d.child(div().text_xs().text_color(muted).child(tr("Не индексируются:"))).child(excluded)
            })
    }

    fn render_preview(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = PreviewSettings::get(cx);
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let mut grid = v_flex().gap_0p5();
        for (i, (key, label, hint)) in crate::preview::KINDS.iter().enumerate() {
            let on = current.on(key);
            let mut next = current.clone();
            if on {
                next.off.insert(key.to_string());
            } else {
                next.off.remove(*key);
            }
            grid = grid.child(
                h_flex()
                    .id(("preview-kind", i))
                    .gap_3()
                    .py_1()
                    .mx_neg_2()
                    .px_2()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|d| d.bg(cx.theme().accent))
                    .child(Checkbox::new(("preview-kind-box", i)).checked(on))
                    .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(label)))
                    .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(tr(hint)))
                    .on_click(cx.listener(move |_, _, _, cx| set_preview_settings(next.clone(), cx))),
            );
        }
        let mut sizes = h_flex().gap_1();
        for (i, (mb, label)) in [(50u64, tr("50 МБ")), (300, tr("300 МБ")), (1000, tr("1 ГБ")), (0, tr("Без ограничения"))]
            .into_iter()
            .enumerate()
        {
            let next = PreviewSettings { max_mb: mb, ..current.clone() };
            sizes = sizes.child(
                Button::new(("preview-max", i))
                    .small()
                    .label(label)
                    .selected(current.max_mb == mb)
                    .on_click(cx.listener(move |_, _, _, cx| set_preview_settings(next.clone(), cx))),
            );
        }
        let system = current.office_system;
        let toggled = PreviewSettings { office_system: !system, ..current.clone() };
        let accent = cx.theme().accent;
        let option = |id: &'static str, on: bool, label: &'static str, hint: &'static str, next: PreviewSettings, cx: &mut Context<Self>| {
            h_flex()
                .id(id)
                .gap_3()
                .py_1()
                .mx_neg_2()
                .px_2()
                .rounded_md()
                .cursor_pointer()
                .hover(move |d| d.bg(accent))
                .child(Checkbox::new(SharedString::from(format!("{id}-box"))).checked(on))
                .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(label)))
                // min_w_0 lets the hint wrap instead of widening the row.
                .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(tr(hint)))
                .on_click(cx.listener(move |_, _, _, cx| set_preview_settings(next.clone(), cx)))
        };
        let c = current;
        // Properties and file details fold with a chevron in the preview.
        let parts = v_flex()
            .gap_0p5()
            .child(option(
                "preview-hints",
                c.hints,
                "Подсказки",
                "«колесо — лупа» и другие строки об управлении",
                PreviewSettings { hints: !c.hints, ..c.clone() },
                cx,
            ))
            .child(option(
                "preview-archive-files",
                c.archive_files,
                "Файлы в архивах",
                "показывать как обычные: файл распаковывается во временную папку",
                PreviewSettings { archive_files: !c.archive_files, ..c.clone() },
                cx,
            ))
            .child(option(
                "preview-player",
                c.player,
                "Видеоплеер",
                "видео играет прямо в предпросмотре; нужен mpv (libmpv), его можно получить на странице «Программы»",
                PreviewSettings { player: !c.player, ..c.clone() },
                cx,
            ))
            .child(option(
                "look-autoplay",
                c.look_autoplay,
                "Быстрый просмотр: автозапуск",
                "видео и музыка в окне по пробелу начинают играть сами",
                PreviewSettings { look_autoplay: !c.look_autoplay, ..c.clone() },
                cx,
            ))
            .child(option(
                "look-fit",
                c.look_fit,
                "Быстрый просмотр: окно по размеру файла",
                "без полей вокруг фото и видео; выключено — окно одного размера",
                PreviewSettings { look_fit: !c.look_fit, ..c },
                cx,
            ));
        v_flex()
            .gap_3()
            .child(div().text_sm().child(tr("Что показывать")))
            .child(grid)
            .child(div().h(px(1.)).bg(border))
            .child(div().text_sm().child(tr("Вокруг предпросмотра")))
            .child(parts)
            .child(div().h(px(1.)).bg(border))
            .child(div().text_sm().child(tr("Тяжёлые файлы")))
            .child(div().text_xs().text_color(muted).child(
                tr("3D, STEP, PSD, PDF, RAW и архивы больше этого размера не открываются в предпросмотре."),
            ))
            .child(sizes)
            .when(cfg!(windows), |d| {
                d.child(
                    h_flex()
                        .id("preview-office-system")
                        .gap_3()
                        .cursor_pointer()
                        .child(Checkbox::new("preview-office-system-box").checked(system))
                        .child(v_flex().flex_1().min_w_0().child(div().text_sm().child(tr("Документы через Windows"))).child(
                            div().text_xs().text_color(muted).child(
                                tr("Word, Excel, PowerPoint, письма и другие файлы показывает тот же обработчик, что и Проводник, если он установлен. Иначе — текст и таблицы FolderFox."),
                            ),
                        ))
                        .on_click(cx.listener(move |_, _, _, cx| set_preview_settings(toggled.clone(), cx))),
                )
            })
    }

    fn render_keys(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, fg, accent, primary) =
            (theme.border, theme.muted_foreground, theme.foreground, theme.accent, theme.primary);
        let query = self.filter.read(cx).value().to_lowercase();
        let rows = keymap::rows(cx);
        let capture = self.capture;

        let chip = |id: ElementId, text: String, recording: bool| {
            div()
                .id(id)
                .px_2()
                .py_0p5()
                .rounded_md()
                .border_1()
                .border_color(if recording { primary } else { border })
                .when(recording, |d| d.bg(accent))
                .text_xs()
                .text_color(if recording { fg } else { muted })
                .cursor_pointer()
                .child(text)
        };

        let mut list = v_flex().id("keymap-list").gap_0p5();
        for group in keymap::GROUPS {
            let group_rows: Vec<_> = rows
                .iter()
                .enumerate()
                .filter(|(_, r)| r.2 == group && (query.is_empty() || matches_command(r.0, &query)))
                .collect();
            if group_rows.is_empty() {
                continue;
            }
            list = list.child(div().pt_3().pb_1().text_xs().text_color(muted).child(tr(group)));
            for (n, (id, label, _, keys, custom)) in group_rows {
                let (id, n) = (*id, n * 32);
                let mut chips = h_flex().gap_2().items_center().flex_wrap().justify_end();
                for (i, key) in keys.iter().enumerate() {
                    let recording = capture == Some(Capture { id, index: Some(i) });
                    let text = if recording { tr("Нажмите…").to_string() } else { keymap::display(key) };
                    chips = chips.child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(chip(("key", n + i).into(), text, recording).on_click(cx.listener(
                                move |this, _, _, cx| this.start_capture(id, Some(i), cx),
                            )))
                            .child(
                                Button::new(("remove", n + i))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .named_tooltip(tr("Удалить сочетание"))
                                    .on_click(cx.listener(move |this, _, _, cx| this.remove_key(id, i, cx))),
                            ),
                    );
                }
                let adding = capture == Some(Capture { id, index: None });
                chips = chips.child(if adding {
                    chip(("adding", n).into(), tr("Нажмите…").to_string(), true).into_any_element()
                } else {
                    Button::new(("add", n))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Plus)
                        .named_tooltip(tr("Добавить сочетание"))
                        .on_click(cx.listener(move |this, _, _, cx| this.start_capture(id, None, cx)))
                        .into_any_element()
                });
                if *custom {
                    chips = chips.child(
                        Button::new(("reset", n))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Undo)
                            .named_tooltip(tr("Вернуть по умолчанию"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                keymap::reset(id, cx);
                                this.capture = None;
                                cx.notify();
                            })),
                    );
                }
                list = list.child(
                    h_flex()
                        .justify_between()
                        .gap_3()
                        .py_1()
                        .border_b_1()
                        .border_color(border)
                        .child(
                            h_flex()
                                .gap_2()
                                .text_sm()
                                .text_color(fg)
                                .child(*label)
                                .when(*custom, |d| d.child(div().text_xs().text_color(primary).child(tr("изменено")))),
                        )
                        .child(chips),
                );
            }
        }

        v_flex()
            .gap_3()
            .w_full()
            .child(Input::new(&self.filter).small())
            .children(self.message.clone().map(|m| div().text_xs().text_color(primary).child(m)))
            .child(list)
            .child(
                h_flex()
                    .justify_between()
                    .pt_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr("Клик по клавише или «+», затем нужное сочетание. Esc — отмена.")),
                    )
                    .child(Button::new("reset-all").small().label(tr("Сбросить все")).on_click(cx.listener(
                        |this, _, _, cx| {
                            keymap::reset_all(cx);
                            this.capture = None;
                            this.message = Some(tr("Все клавиши по умолчанию").into());
                            cx.notify();
                        },
                    ))),
            )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    #[test]
    fn post_import_restart_waits_for_active_jobs() {
        assert_eq!(
            super::restart_blocked_note(true),
            Some("Сначала дождитесь конца файловых операций")
        );
        assert!(super::restart_blocked_note(false).is_none());
    }

    #[test]
    fn changed_settings_ignore_fresh_defaults_and_internal_state() {
        use super::{Appearance, General, PreviewSettings, collect_changed_settings};
        let g = General::default();
        let a = Appearance::default().with_defaults(None);
        let p = PreviewSettings::default();
        assert!(collect_changed_settings(&g, &a, &p).is_empty());

        let mut g = g;
        g.first_run_prompted = true;
        g.last_seen_version = "0.8.0".into();
        g.had_existing_config = true;
        g.update_mirror = "https://mirror.example".into();
        g.ui.layout_version = 1;
        g.menu_rows.insert("more".into(), "hidden".into());
        assert!(
            collect_changed_settings(&g, &a, &p).is_empty(),
            "internal state must never appear as a changed setting"
        );
    }

    #[test]
    fn changed_settings_detect_and_reset_each_group() {
        use super::{Appearance, General, PreviewSettings, collect_changed_settings, reset_changed};
        use crate::design::style::{ContrastPolicy, DesignLayout, DesignSpec};

        let mut g = General::default();
        let mut a = Appearance::default().with_defaults(None);
        let mut p = PreviewSettings::default();

        g.show_hidden = !g.show_hidden;
        g.search = "builtin".into();
        g.ui.show_sidebar = !g.ui.show_sidebar;
        g.ui.tab_style = "pills".into();
        g.ui.feat_tags = !g.ui.feat_tags;
        a.mode = "dark".into();
        a.radius = Some(6.0);
        a.glass.on = true;
        a.glass.contrast_policy = ContrastPolicy::Protect;
        a.design = Some(DesignSpec {
            surface: None,
            layout: Some(DesignLayout {
                radius: 10.0,
                islands_gap: 4.0,
                density: Default::default(),
                border_style: Default::default(),
                selection_style: Default::default(),
                tab_style: Default::default(),
            }),
        });
        p.max_mb = 500;
        p.hints = false;

        let list = collect_changed_settings(&g, &a, &p);
        for id in [
            "show_hidden",
            "search",
            "show_sidebar",
            "tab_style",
            "feat_tags",
            "mode",
            "radius",
            "glass.on",
            "glass.contrast_policy",
            "design",
            "max_mb",
            "hints",
        ] {
            assert!(list.iter().any(|s| s.id == id), "missing changed setting {id}");
        }
        for item in &list {
            let (mut g2, mut a2, mut p2) = (g.clone(), a.clone(), p.clone());
            reset_changed(item.reset, &mut g2, &mut a2, &mut p2);
            let after = collect_changed_settings(&g2, &a2, &p2);
            assert!(after.iter().all(|s| s.id != item.id), "{} was not reset", item.id);
            assert_eq!(
                after.len() + 1,
                list.len(),
                "resetting {} changed other settings",
                item.id
            );
        }
    }
}
