//! Settings that differ from their defaults: collecting and resetting them.

use super::*;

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
    if g.ui_icon_pack != dg.ui_icon_pack {
        push_setting(
            &mut out,
            "ui_icon_pack",
            Page::Look,
            "Иконки интерфейса",
            icon_pack_summary(&g.ui_icon_pack),
            tr("Как у файлов").to_string(),
            ChangedReset::General("ui_icon_pack"),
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
    general_bool!(selection_checkboxes, "Флажки выделения в таблице");
    if g.folder_sort != dg.folder_sort {
        push_setting(
            &mut out,
            "folder_sort",
            Page::General,
            "Расположение папок при сортировке",
            tr(g.folder_sort.label()).to_string(),
            tr(dg.folder_sort.label()).to_string(),
            ChangedReset::General("folder_sort"),
        );
    }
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
            auto_update_label(),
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
    let effective_radius_override = a.radius_override();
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
            "ui_icon_pack" => g.ui_icon_pack.clone_from(&dg.ui_icon_pack),
            "icon_pack" => g.icon_pack.clone_from(&dg.icon_pack),
            "disk_queue_max_per_disk" => g.disk_queue_max_per_disk = dg.disk_queue_max_per_disk,
            "fields_open" => g.fields_open = dg.fields_open,
            "show_link_targets" => g.show_link_targets = dg.show_link_targets,
            "show_hidden" => g.show_hidden = dg.show_hidden,
            "show_parent_row" => g.show_parent_row = dg.show_parent_row,
            "selection_checkboxes" => g.selection_checkboxes = dg.selection_checkboxes,
            "folder_sort" => g.folder_sort = dg.folder_sort,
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
            "radius" => set_radius(a, None),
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
