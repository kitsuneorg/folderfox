//! The installer's own tiny ru/en string table.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Ru,
    En,
}

/// Primary language id of Russian (`LANG_RUSSIAN`).
const LANG_RUSSIAN: u16 = 0x19;

impl Lang {
    /// Picks the language: a Windows UI language id when known (primary
    /// language 0x19 = Russian), else the `LANG`-style environment value.
    pub fn pick(win_ui_lang: Option<u16>, env: Option<&str>) -> Lang {
        if let Some(id) = win_ui_lang {
            return if id & 0x3ff == LANG_RUSSIAN { Lang::Ru } else { Lang::En };
        }
        match env {
            Some(v) if v.to_ascii_lowercase().starts_with("ru") => Lang::Ru,
            _ => Lang::En,
        }
    }

    /// The language of the running system.
    pub fn detect() -> Lang {
        let env = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()));
        Lang::pick(crate::win::ui_language(), env.as_deref())
    }

    /// An error in this language. Errors are worded in English where they
    /// happen (a silent install prints them); the window shows them this way.
    pub fn explain(self, error: &str) -> String {
        if self == Lang::En {
            return error.into();
        }
        // "folder" is a problem: the problem may have its own line below.
        let (subject, problem) = match error.strip_prefix('"').and_then(|e| e.split_once("\" ")) {
            Some((path, rest)) => (format!("«{path}»: "), rest),
            None => (String::new(), error),
        };
        for (en, ru) in ERRORS_RU {
            match en.split_once("{}") {
                None if *en == problem => return format!("{subject}{ru}"),
                None => {}
                Some((head, tail)) => {
                    let value = problem.strip_prefix(head).and_then(|p| p.strip_suffix(tail));
                    if let Some(value) = value {
                        let value = ERRORS_RU.iter().find(|(en, _)| *en == value).map_or(value, |(_, ru)| ru);
                        return format!("{subject}{}", ru.replace("{}", value));
                    }
                }
            }
        }
        error.into()
    }

    pub fn s(self) -> &'static Strings {
        match self {
            Lang::Ru => &RU,
            Lang::En => &EN,
        }
    }
}

const ERRORS_RU: &[(&str, &str)] = &[
    ("cancelled", "отменено"),
    ("is not a usable folder: {}", "эта папка не подходит: {}"),
    ("it contains forbidden characters", "в имени есть недопустимые символы"),
    ("network and device paths are not supported", "сетевые пути и пути устройств не поддерживаются"),
    ("it must be an absolute path like C:\\Folder", "нужен полный путь вида C:\\Папка"),
    ("it contains empty, \".\" or \"..\" parts", "в пути есть пустые части, «.» или «..»"),
    ("a part of it ends with a space or dot, or contains a colon", "часть пути кончается пробелом или точкой либо содержит двоеточие"),
    ("is a drive root; pick a folder", "это корень диска, выберите папку"),
    ("is a system or profile folder; pick a subfolder (for example {})", "это системная папка или папка профиля, выберите вложенную (например, {})"),
    ("contains system or profile folders; pick a subfolder", "внутри есть системные папки или папки профиля, выберите вложенную"),
    ("is inside the Windows folder", "это папка внутри Windows"),
    ("does not contain a FolderFox install", "здесь нет установленного FolderFox"),
    ("is not the all-users install of FolderFox", "это не установка FolderFox для всех пользователей"),
    ("an all-users install must be inside {}", "установка для всех пользователей должна быть внутри {}"),
    ("the administrator step failed (exit code {})", "шаг с правами администратора не удался (код {})"),
    ("could not start the administrator step: {}", "шаг с правами администратора не запустился: {}"),
    ("the elevated process did not start", "процесс с правами администратора не запустился"),
    ("no exit code from the elevated process", "процесс с правами администратора не сообщил результат"),
    ("could not create a temporary folder", "не удалось создать временную папку"),
    ("not supported on this system", "не поддерживается в этой системе"),
    ("registry {}", "реестр {}"),
    ("folderfox.exe: access denied", "folderfox.exe: нет доступа"),
];

pub struct Strings {
    pub tagline: &'static str,
    pub install: &'static str,
    pub update: &'static str,
    pub options: &'static str,
    pub whats_new: &'static str,
    pub back: &'static str,
    pub cancel: &'static str,
    pub close: &'static str,
    pub launch: &'static str,
    pub version: &'static str,
    pub installed_version: &'static str,
    pub folder: &'static str,
    pub browse: &'static str,
    pub for_me: &'static str,
    pub for_all: &'static str,
    pub needs_admin: &'static str,
    pub start_menu: &'static str,
    pub desktop: &'static str,
    pub open_in: &'static str,
    pub default_fm: &'static str,
    pub libmpv: &'static str,
    pub installing: &'static str,
    pub updating: &'static str,
    pub waiting_admin: &'static str,
    pub done_install: &'static str,
    pub done_update: &'static str,
    pub failed: &'static str,
    pub cancelled: &'static str,
    pub demo: &'static str,
    pub no_notes: &'static str,
    pub notes_link: &'static str,
    pub uninstall_title: &'static str,
    pub uninstall_ask: &'static str,
    pub uninstall: &'static str,
    pub keep_settings: &'static str,
    pub uninstalling: &'static str,
    pub done_uninstall: &'static str,
    /// Label of the Explorer menu entry ("Open in FolderFox").
    pub open_in_label: &'static str,
}

pub const RU: Strings = Strings {
    tagline: "Быстрый файловый менеджер",
    install: "Установить",
    update: "Обновить",
    options: "Параметры",
    whats_new: "Что нового",
    back: "Назад",
    cancel: "Отмена",
    close: "Закрыть",
    launch: "Запустить FolderFox",
    version: "Версия",
    installed_version: "Установлена версия",
    folder: "Папка установки",
    browse: "Обзор…",
    for_me: "Только для меня",
    for_all: "Для всех пользователей",
    needs_admin: "нужны права администратора",
    start_menu: "Ярлык в меню «Пуск»",
    desktop: "Ярлык на рабочем столе",
    open_in: "«Открыть в FolderFox» в меню папок и дисков Проводника",
    default_fm: "Файловый менеджер по умолчанию (удаление вернёт прежний)",
    libmpv: "libmpv: видео и музыка в предпросмотре (mpv, GPL)",
    installing: "Установка…",
    updating: "Обновление…",
    waiting_admin: "Ожидание подтверждения прав администратора…",
    done_install: "FolderFox установлен",
    done_update: "FolderFox обновлён",
    failed: "Не удалось установить",
    cancelled: "Установка отменена",
    demo: "Демонстрационный режим: установщик собран без файлов программы, ничего не меняется.",
    no_notes: "Для этой версии нет описания изменений.",
    notes_link: "Все релизы: github.com/kitsuneorg/folderfox/releases",
    uninstall_title: "Удаление FolderFox",
    uninstall_ask: "Удалить FolderFox с этого компьютера?",
    uninstall: "Удалить",
    keep_settings: "Сохранить настройки (%APPDATA%\\FolderFox)",
    uninstalling: "Удаление…",
    done_uninstall: "FolderFox удалён",
    open_in_label: "Открыть в FolderFox",
};

pub const EN: Strings = Strings {
    tagline: "A fast file manager",
    install: "Install",
    update: "Update",
    options: "Options",
    whats_new: "What's new",
    back: "Back",
    cancel: "Cancel",
    close: "Close",
    launch: "Launch FolderFox",
    version: "Version",
    installed_version: "Installed version",
    folder: "Install folder",
    browse: "Browse…",
    for_me: "Just for me",
    for_all: "All users",
    needs_admin: "needs administrator rights",
    start_menu: "Start menu shortcut",
    desktop: "Desktop shortcut",
    open_in: "\"Open in FolderFox\" in the Explorer menu of folders and drives",
    default_fm: "Default file manager (uninstall puts the previous one back)",
    libmpv: "libmpv: video and music player in the preview (mpv, GPL)",
    installing: "Installing…",
    updating: "Updating…",
    waiting_admin: "Waiting for administrator approval…",
    done_install: "FolderFox is installed",
    done_update: "FolderFox is updated",
    failed: "Installation failed",
    cancelled: "Installation cancelled",
    demo: "Demo mode: this installer was built without the program files, nothing is changed.",
    no_notes: "There are no release notes for this version.",
    notes_link: "All releases: github.com/kitsuneorg/folderfox/releases",
    uninstall_title: "Uninstall FolderFox",
    uninstall_ask: "Remove FolderFox from this computer?",
    uninstall: "Uninstall",
    keep_settings: "Keep settings (%APPDATA%\\FolderFox)",
    uninstalling: "Uninstalling…",
    done_uninstall: "FolderFox is removed",
    open_in_label: "Open in FolderFox",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_language_wins() {
        // 0x0419 ru-RU, 0x0809 en-GB, 0x0422 uk-UA (not Russian).
        assert_eq!(Lang::pick(Some(0x0419), Some("en_US")), Lang::Ru);
        assert_eq!(Lang::pick(Some(0x0809), Some("ru_RU")), Lang::En);
        assert_eq!(Lang::pick(Some(0x0422), None), Lang::En);
    }

    #[test]
    fn errors_are_explained() {
        let ru = |e: &str| Lang::Ru.explain(e);
        assert_eq!(ru("\"C:\\\" is a drive root; pick a folder"), "«C:\\»: это корень диска, выберите папку");
        assert_eq!(
            ru("\"x\" is not a usable folder: it contains forbidden characters"),
            "«x»: эта папка не подходит: в имени есть недопустимые символы"
        );
        assert_eq!(ru("the administrator step failed (exit code 5)"), "шаг с правами администратора не удался (код 5)");
        assert_eq!(ru("something else"), "something else");
        assert_eq!(Lang::En.explain("cancelled"), "cancelled");
        // Every folder error of the safety check has a line.
        for dir in ["C:\\", "C:\\Windows\\x", "C:\\Users", "\\\\nas\\x", "x", "C:\\a..\\b", "C:\\a\\..\\b", "C:\\a?b"] {
            let error = crate::safety::check_install_dir_in(dir, &Default::default()).unwrap_err();
            assert!(!ru(&error).contains(" is ") && !ru(&error).contains(" it "), "{error}");
        }
    }

    #[test]
    fn env_language_is_the_fallback() {
        assert_eq!(Lang::pick(None, Some("ru_RU.UTF-8")), Lang::Ru);
        assert_eq!(Lang::pick(None, Some("RU")), Lang::Ru);
        assert_eq!(Lang::pick(None, Some("de_DE.UTF-8")), Lang::En);
        assert_eq!(Lang::pick(None, None), Lang::En);
    }

    #[test]
    fn tables_have_no_empty_strings() {
        for s in [&RU, &EN] {
            assert!(!s.install.is_empty() && !s.update.is_empty() && !s.open_in_label.is_empty());
            assert!(!s.uninstall.is_empty() && !s.launch.is_empty());
        }
    }
}
