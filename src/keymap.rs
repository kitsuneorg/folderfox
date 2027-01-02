//! All commands with their default keys, user overrides and live rebinding.
//!
//! Overrides live in `%APPDATA%\FolderFox\keymap.json`, only for commands whose
//! keys differ from the defaults:
//!
//! ```json
//! {"Refresh": ["ctrl-r", "f5"], "ToggleHidden": []}
//! ```
//!
//! Applying a change clears GPUI's keymap, restores the component library's
//! own bindings (snapshot taken at start) and adds ours, so no restart is needed.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::*;

use crate::{pane, workspace};

pub struct ActionDef {
    /// Stable id used in keymap.json.
    pub id: &'static str,
    pub label: &'static str,
    pub group: &'static str,
    /// GPUI key context the binding applies in.
    pub context: &'static str,
    pub defaults: &'static [&'static str],
    pub make: fn() -> Box<dyn Action>,
}

const PANE: &str = "FilePane && !Input";
const WS: &str = "Workspace";
const WS_NO_INPUT: &str = "Workspace && !Input";

macro_rules! def {
    ($id:literal, $label:literal, $group:literal, $ctx:expr, [$($key:literal),*], $action:expr) => {
        ActionDef {
            id: $id,
            label: $label,
            group: $group,
            context: $ctx,
            defaults: &[$($key),*],
            make: || Box::new($action) as Box<dyn Action>,
        }
    };
}

pub const GROUPS: [&str; 5] = ["Навигация", "Файлы", "Выделение", "Вкладки и панели", "Вид и поиск"];

/// macOS-native defaults applied on top of `actions()`. Windows and Linux
/// bindings remain untouched.
#[cfg(any(target_os = "macos", test))]
fn macos_defaults_for(id: &str) -> Option<&'static [&'static str]> {
    Some(match id {
        "CopyFiles" => &["cmd-c"],
        "CutFiles" => &["cmd-x"],
        "PasteFiles" => &["cmd-v"],
        "SelectAll" => &["cmd-a"],
        "Undo" => &["cmd-z"],
        "Redo" => &["cmd-shift-z"],
        "CloseTab" => &["cmd-w"],
        "NewTab" => &["cmd-t"],
        "ReopenTab" => &["cmd-shift-t"],
        "NewWindow" => &["cmd-n"],
        "NewFolder" => &["cmd-shift-n"],
        "FocusFilter" => &["cmd-f"],
        "FocusSearch" => &["cmd-e"],
        "FocusAddress" => &["cmd-l", "alt-d"],
        "GoToClipboardPath" => &["cmd-shift-l"],
        "OpenSettings" => &["cmd-,"],
        "Refresh" => &["cmd-r"],
        "CopyPath" => &["cmd-shift-c"],
        "ZoomIn" => &["cmd-=", "cmd-+"],
        "ZoomOut" => &["cmd--"],
        "ZoomReset" => &["cmd-0"],
        "OpenPalette" => &["cmd-shift-p", "cmd-k"],
        "QuickJumpOpen" => &["cmd-p"],
        // Cmd+H is reserved for macOS Hide Application.
        "ToggleHidden" => &["cmd-shift-."],
        "DeleteToTrash" => &["cmd-backspace", "delete"],
        "DeletePermanently" => &["shift-delete", "cmd-alt-backspace"],
        _ => return None,
    })
}

pub fn actions() -> Vec<ActionDef> {
    use pane::*;
    use workspace::*;
    let defs = vec![
        def!("Open", "Открыть", "Навигация", PANE, ["enter"], Open),
        def!("GoUp", "Вверх", "Навигация", PANE, ["backspace", "alt-up"], GoUp),
        def!("GoBack", "Назад", "Навигация", WS_NO_INPUT, ["alt-left"], GoBack),
        def!("GoForward", "Вперёд", "Навигация", WS_NO_INPUT, ["alt-right"], GoForward),
        def!("Refresh", "Обновить", "Навигация", PANE, ["ctrl-r"], Refresh),
        def!("FocusAddress", "Адресная строка", "Навигация", WS, ["ctrl-l", "alt-d"], FocusAddress),
        def!("GoToClipboardPath", "Перейти по пути из буфера обмена", "Навигация", WS, ["ctrl-shift-l"], GoToClipboardPath),
        def!("FocusNextRegion", "Следующая область", "Навигация", WS, ["ctrl-f6"], FocusNextRegion),
        def!("FocusPrevRegion", "Предыдущая область", "Навигация", WS, ["ctrl-shift-f6"], FocusPrevRegion),
        def!("TypePath", "Ввести путь (с /)", "Навигация", PANE, ["/"], TypePath),
        def!("CopyOrRefresh", "Копировать в другую панель (в одной панели: обновить)", "Файлы", PANE, ["f5"], CopyOrRefresh),
        def!("MoveToOther", "Переместить в другую панель", "Файлы", PANE, ["f6"], MoveToOther),
        def!("CopyFiles", "Копировать", "Файлы", PANE, ["ctrl-c", "ctrl-insert"], CopyFiles),
        def!("DuplicateFiles", "Дублировать", "Файлы", PANE, [], DuplicateFiles),
        def!("OpenInNewWindow", "Открыть в новом окне", "Файлы", PANE, ["ctrl-shift-enter"], OpenInNewWindow),
        def!("OpenInNewTab", "Открыть в новой вкладке", "Файлы", PANE, ["ctrl-enter"], OpenInNewTab),
        def!("CopyPath", "Копировать путь", "Файлы", PANE, ["ctrl-shift-c"], CopyPath),
        def!("CopyNames", "Копировать имена", "Файлы", PANE, [], CopyNames),
        def!("CutFiles", "Вырезать", "Файлы", PANE, ["ctrl-x"], CutFiles),
        def!("PasteFiles", "Вставить", "Файлы", PANE, ["ctrl-v", "shift-insert"], PasteFiles),
        def!("Undo", "Отменить", "Файлы", WS_NO_INPUT, ["ctrl-z"], Undo),
        def!("Redo", "Повторить", "Файлы", WS_NO_INPUT, ["ctrl-shift-z", "ctrl-y"], Redo),
        def!("Rename", "Переименовать", "Файлы", PANE, ["f2"], Rename),
        def!("BatchRenameOpen", "Переименовать несколько", "Файлы", PANE, ["ctrl-shift-r"], BatchRenameOpen),
        def!("NewFolder", "Новая папка", "Файлы", PANE, ["ctrl-shift-n"], NewFolder),
        def!("MoveToNewFolder", "Новая папка из выделения…", "Файлы", PANE, [], MoveToNewFolder),
        def!("FindDuplicates", "Найти дубликаты…", "Вид и поиск", WS, ["ctrl-alt-d"], FindDuplicates),
        def!("CreateArchive", "Создать архив", "Файлы", PANE, ["alt-f5"], CreateArchive),
        def!("CompressToOtherPane", "Сжать в другую панель", "Файлы", WS, [], CompressToOtherPane),
        def!("ExtractHere", "Распаковать сюда", "Файлы", PANE, [], ExtractHere),
        def!("ExtractToFolder", "Распаковать в папку", "Файлы", PANE, ["alt-f9"], ExtractToFolder),
        def!("ExtractToOtherPane", "Распаковать в другую панель", "Файлы", WS, [], ExtractToOtherPane),
        def!("QuickConvert", "Быстрая конвертация (колесо)", "Файлы", PANE, ["ctrl-alt-q"], QuickConvert),
        def!("ShowProperties", "Свойства", "Файлы", PANE, ["alt-enter"], ShowProperties),
        def!("DeleteToTrash", "Удалить в корзину", "Файлы", PANE, ["delete"], DeleteToTrash),
        def!("DeletePermanently", "Удалить навсегда", "Файлы", PANE, ["shift-delete"], DeletePermanently),
        def!("ContextMenu", "Контекстное меню", "Файлы", PANE, ["shift-f10", "menu"], ContextMenu),
        def!("SelectPrev", "Курсор вверх", "Выделение", PANE, ["up"], SelectPrev),
        def!("SelectNext", "Курсор вниз", "Выделение", PANE, ["down"], SelectNext),
        def!("SelectFirst", "В начало", "Выделение", PANE, ["home"], SelectFirst),
        def!("SelectLast", "В конец", "Выделение", PANE, ["end"], SelectLast),
        def!("SelectPageUp", "Страница вверх", "Выделение", PANE, ["pageup"], SelectPageUp),
        def!("SelectPageDown", "Страница вниз", "Выделение", PANE, ["pagedown"], SelectPageDown),
        def!("ExtendPrev", "Расширить вверх", "Выделение", PANE, ["shift-up"], ExtendPrev),
        def!("ExtendNext", "Расширить вниз", "Выделение", PANE, ["shift-down"], ExtendNext),
        def!("ExtendFirst", "Расширить до начала", "Выделение", PANE, ["shift-home"], ExtendFirst),
        def!("ExtendLast", "Расширить до конца", "Выделение", PANE, ["shift-end"], ExtendLast),
        def!("ExtendPageUp", "Расширить на страницу вверх", "Выделение", PANE, ["shift-pageup"], ExtendPageUp),
        def!("ExtendPageDown", "Расширить на страницу вниз", "Выделение", PANE, ["shift-pagedown"], ExtendPageDown),
        def!("SelectAll", "Выделить всё", "Выделение", PANE, ["ctrl-a"], SelectAll),
        def!("InvertSelection", "Инвертировать выделение", "Выделение", PANE, ["ctrl-shift-i"], InvertSelection),
        def!("SelectSameExt", "Выделить с тем же расширением", "Выделение", PANE, ["ctrl-shift-e"], SelectSameExt),
        def!("SelectLeft", "Влево (значки)", "Выделение", PANE, ["left"], SelectLeft),
        def!("SelectRight", "Вправо (значки)", "Выделение", PANE, ["right"], SelectRight),
        def!("ExtendLeft", "Расширить влево (значки)", "Выделение", PANE, ["shift-left"], ExtendLeft),
        def!("ExtendRight", "Расширить вправо (значки)", "Выделение", PANE, ["shift-right"], ExtendRight),
        def!("ZoomIn", "Крупнее интерфейс", "Вид и поиск", WS, ["ctrl-=", "ctrl-+"], ZoomIn),
        def!("ZoomOut", "Мельче интерфейс", "Вид и поиск", WS, ["ctrl--"], ZoomOut),
        def!("ZoomReset", "Автомасштаб интерфейса", "Вид и поиск", WS, ["ctrl-0"], ZoomReset),
        def!("OpenPalette", "Палитра команд", "Вид и поиск", WS, ["ctrl-shift-p", "ctrl-k"], OpenPalette),
        def!("QuickJumpOpen", "Перейти к папке", "Навигация", WS, ["ctrl-p"], QuickJumpOpen),
        def!("OpenSemanticSearch", "Умный поиск (по смыслу)", "Вид и поиск", WS, ["ctrl-alt-f"], OpenSemanticSearch),
        def!("OpenTerminal", "Терминал здесь", "Файлы", WS, ["ctrl-`", "f4"], OpenTerminal),
        def!("ToggleFolderSizes", "Размеры папок", "Вид и поиск", WS, ["ctrl-shift-s"], ToggleFolderSizes),
        def!("ComparePanes", "Сравнить панели", "Вкладки и панели", WS, ["ctrl-shift-d"], ComparePanes),
        def!("ClearSelection", "Снять выделение", "Выделение", PANE, ["escape"], ClearSelection),
        def!("NewTab", "Новая вкладка", "Вкладки и панели", WS, ["ctrl-t"], NewTab),
        def!("NewWindow", "Новое окно", "Вкладки и панели", WS, ["ctrl-n"], NewWindow),
        def!("CloseTab", "Закрыть вкладку", "Вкладки и панели", WS, ["ctrl-w"], CloseTab),
        def!("ReopenTab", "Вернуть закрытую вкладку", "Вкладки и панели", WS, ["ctrl-shift-t"], ReopenTab),
        def!("SearchTabs", "Поиск по вкладкам", "Вкладки и панели", WS, ["ctrl-shift-b"], SearchTabs),
        def!("PinTab", "Закрепить / открепить вкладку", "Вкладки и панели", WS, [], PinTab),
        def!("RenameTab", "Переименовать вкладку", "Вкладки и панели", WS, [], RenameTab),
        def!("CloseDuplicateTabs", "Закрыть дубликаты вкладок", "Вкладки и панели", WS, [], CloseDuplicateTabs),
        def!("SplitHorizontal", "Разделить по горизонтали", "Вкладки и панели", WS, ["ctrl-shift-\\"], SplitHorizontal),
        def!("SplitVertical", "Разделить по вертикали", "Вкладки и панели", WS, ["ctrl-alt-v"], SplitVertical),
        def!("CloseSplitPane", "Закрыть панель сплита", "Вкладки и панели", WS, [], CloseSplitPane),
        def!("NextTab", "Следующая вкладка", "Вкладки и панели", WS, ["ctrl-tab"], NextTab),
        def!("PrevTab", "Предыдущая вкладка", "Вкладки и панели", WS, ["ctrl-shift-tab"], PrevTab),
        def!("MoveTabToNewWindow", "Вкладку в новое окно", "Вкладки и панели", WS, [], MoveTabToNewWindow),
        def!("ToggleDual", "Две панели", "Вкладки и панели", WS, ["ctrl-\\"], ToggleDual),
        def!("SwapPanes", "Поменять панели местами", "Вкладки и панели", WS, ["ctrl-u"], SwapPanes),
        def!("SyncOtherPane", "Открыть эту папку в другой панели", "Вкладки и панели", WS, ["alt-o"], SyncOtherPane),
        def!("OpenInOtherPane", "Открыть в другой панели", "Вкладки и панели", WS, ["ctrl-alt-enter"], OpenInOtherPane),
        def!("SwitchSide", "Другая панель", "Вкладки и панели", WS_NO_INPUT, ["tab"], SwitchSide),
        def!("FocusFilter", "Фильтр", "Вид и поиск", WS, ["ctrl-f"], FocusFilter),
        def!("FocusSearch", "Поиск по диску", "Вид и поиск", WS, ["ctrl-e"], FocusSearch),
        def!("TogglePreview", "Предпросмотр", "Вид и поиск", WS, ["alt-p"], TogglePreview),
        def!("ToggleHidden", "Скрытые файлы", "Вид и поиск", PANE, ["ctrl-h"], ToggleHidden),
        def!("OpenSettings", "Настройки", "Вид и поиск", WS, ["ctrl-,"], OpenSettings),
        def!("PinFolder", "Закрепить папку", "Навигация", WS, ["ctrl-d"], PinFolder),
        def!("ToggleFilters", "Фильтры и группы", "Вид и поиск", WS, ["ctrl-shift-f"], ToggleFilters),
        def!("ToggleFocusMode", "Режим фокуса", "Вид и поиск", WS, ["alt-shift-f"], ToggleFocusMode),
        def!("ToggleRail", "Свернуть/развернуть боковую панель", "Вид и поиск", WS, ["alt-shift-r"], ToggleRail),
        def!("OpenQuickCompare", "Быстрое сравнение папок", "Файлы", WS, [], OpenQuickCompare),
        def!("CompareFiles", "Сравнить файлы", "Файлы", WS, ["shift-f2"], CompareFiles),
        #[cfg(feature = "dev")]
        def!("OpenSmartCollections", "Умные коллекции", "Вид и поиск", WS, [], OpenSmartCollections),
        def!("OpenCustomActions", "Пользовательские действия", "Файлы", WS, [], OpenCustomActions),
        def!("OpenTimeMachine", "Машина времени", "Файлы", WS, ["ctrl-shift-h"], OpenTimeMachine),
        def!("ToggleFreezeOrder", "Закрепить порядок строк", "Вид и поиск", PANE, ["alt-f"], ToggleFreezeOrder),
        def!("QuickLook", "Быстрый просмотр (DirectLook)", "Вид и поиск", PANE, ["space"], QuickLook),
        def!("OpenDiskUsage", "Анализ диска", "Вид и поиск", WS, ["ctrl-alt-u"], OpenDiskUsage),
        def!("OpenDownloads", "Вкладка «Загрузки»", "Вид и поиск", WS, ["ctrl-j"], OpenDownloads),
        def!("OpenShelf", "Полка (накопитель файлов)", "Файлы", WS, ["ctrl-alt-s"], OpenShelf),
        def!("OpenWorkspaces", "Рабочие пространства", "Вкладки и панели", WS, ["ctrl-alt-w"], OpenWorkspaces),
        def!("ToggleHopMode", "Переход по подсказкам", "Навигация", WS, ["alt-j"], ToggleHopMode),
        def!("AddToShelf", "Добавить на Полку", "Файлы", PANE, ["ctrl-shift-a"], AddToShelf),
        def!("OpenTagPicker", "Цветные теги", "Файлы", PANE, ["ctrl-alt-t"], OpenTagPicker),
        def!("OpenOrganizer", "Автоорганизатор папки", "Файлы", WS, ["ctrl-alt-o"], OpenOrganizer),
        def!("OpenPropChooser", "Колонки свойств", "Вид и поиск", WS, ["ctrl-alt-c"], OpenPropChooser),
        def!("OpenGitPanel", "Git-панель (ветка, Pull/Push)", "Файлы", WS, ["ctrl-alt-g"], OpenGitPanel),
        def!("OpenRecycleBin", "Корзина", "Файлы", WS, ["ctrl-alt-r"], OpenRecycleBin),
        def!("OpenCloudManager", "Облака и FTP (Nextcloud/Immich/Cloudreve)", "Навигация", WS, ["ctrl-alt-k"], OpenCloudManager),
        def!("OpenLocalSend", "LocalSend — передача по сети", "Файлы", WS, ["ctrl-alt-l"], OpenLocalSend),
        def!("RotateImageCw", "Повернуть фото на 90° вправо", "Файлы", PANE, ["ctrl-alt-right"], RotateImageCw),
        def!("RotateImageCcw", "Повернуть фото на 90° влево", "Файлы", PANE, ["ctrl-alt-left"], RotateImageCcw),
        def!("ResetUiLayout", "Восстановить расположение интерфейса", "Вид и поиск", WS, [], ResetUiLayout),
        #[cfg(feature = "dev")]
        def!("CreateTestData", "Создать тестовые данные", "Файлы", WS, [], CreateTestData),
        #[cfg(feature = "dev")]
        def!("OpenDesignGallery", "Галерея компонентов FolderFox", "Вид и поиск", WS, [], OpenDesignGallery),
    ];
    #[cfg(target_os = "macos")]
    let defs = defs
        .into_iter()
        .map(|mut def| {
            if let Some(mac) = macos_defaults_for(def.id) {
                def.defaults = mac;
            }
            def
        })
        .collect();
    defs
}

pub struct Keymap {
    defs: Vec<ActionDef>,
    /// Bindings registered by the component library, restored on every apply.
    base: Vec<KeyBinding>,
    overrides: BTreeMap<String, Vec<String>>,
}

impl Global for Keymap {}

fn file() -> Option<PathBuf> {
    crate::util::config_dir().map(|dir| dir.join("keymap.json"))
}

fn clean_overrides(
    defs: &[ActionDef],
    overrides: &mut BTreeMap<String, Vec<String>>,
    mut is_valid: impl FnMut(&ActionDef, &str) -> bool,
) {
    overrides.retain(|id, keys| {
        let Some(def) = defs.iter().find(|d| d.id == id) else { return false };
        let was_non_empty = !keys.is_empty();
        keys.retain(|k| is_valid(def, k));
        // A stale hand-edited key list that becomes empty is not an explicit
        // unbind: drop it so the defaults come back. Explicit `[]` stays.
        !was_non_empty || !keys.is_empty()
    });
}

fn load_overrides_from(path: &std::path::Path) -> BTreeMap<String, Vec<String>> {
    use folderfox_core::config;
    let text = match config::read_config_retry(path) {
        Ok(text) => {
            config::clear_unreadable(path);
            text
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(_) => {
            config::mark_unreadable(path);
            return BTreeMap::new();
        }
    };
    if text.trim().is_empty() {
        if config::backup_corrupt(path).is_none() && path.is_file() {
            config::mark_unreadable(path);
        }
        return BTreeMap::new();
    }
    match serde_json::from_str::<BTreeMap<String, Vec<String>>>(&text) {
        Ok(overrides) => overrides,
        Err(_) => {
            if config::backup_corrupt(path).is_none() && path.is_file() {
                config::mark_unreadable(path);
            }
            BTreeMap::new()
        }
    }
}

/// Call after `gpui_kit::init`, so the library's bindings are in the snapshot.
pub fn init(cx: &mut App) {
    let base: Vec<KeyBinding> = cx.key_bindings().borrow().bindings().cloned().collect();
    let defs = actions();
    let mut overrides = file().map(|f| load_overrides_from(&f)).unwrap_or_default();
    clean_overrides(&defs, &mut overrides, |def, key| {
        let ctx = KeyBindingContextPredicate::parse(def.context).ok().map(Rc::new);
        KeyBinding::load(key, (def.make)(), ctx, false, None, cx).is_ok()
    });
    cx.set_global(Keymap { defs, base, overrides });
    apply(cx);
}

fn apply(cx: &mut App) {
    let km = cx.global::<Keymap>();
    let mut bindings = km.base.clone();
    // Internal Tab overrides deeper than `Root` so GPUI's `Root::Tab`/`TabPrev`
    // (which run before `capture_key_down`) do not steal focus to toolbar buttons
    // or blur the address bar / QuickJump input.
    bindings.extend([
        KeyBinding::new("shift-tab", crate::workspace::SwitchSidePrev, Some(WS)),
        KeyBinding::new("tab", crate::workspace::AddressComplete, Some("AddressBar")),
        KeyBinding::new("shift-tab", crate::workspace::AddressCompletePrev, Some("AddressBar")),
        KeyBinding::new("tab", crate::workspace::QuickJumpToggleMode, Some("QuickJump")),
        KeyBinding::new("shift-tab", crate::workspace::QuickJumpToggleMode, Some("QuickJump")),
        KeyBinding::new("escape", crate::workspace::QuickJumpClosePeek, Some("QuickJump")),
    ]);
    #[cfg(target_os = "macos")]
    bindings.push(KeyBinding::new("cmd-q", crate::Quit, None));
    for def in &km.defs {
        let context = KeyBindingContextPredicate::parse(def.context).ok().map(Rc::new);
        let layouts = layout_keys();
        for key in effective(km, def) {
            // Invalid strings in a hand-edited file are skipped. Each binding
            // also gets the spellings of the same physical keys on the other
            // installed layouts, so shortcuts work whatever layout is on.
            for key in std::iter::once(key.clone()).chain(layout_aliases(&key, &layouts)) {
                if let Ok(binding) = KeyBinding::load(&key, (def.make)(), context.clone(), false, None, cx) {
                    bindings.push(binding);
                }
            }
        }
    }
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
}

/// US punctuation keys whose character depends on the keyboard layout.
#[cfg(windows)]
const PUNCT: [char; 11] = [',', '.', '/', ';', '\'', '[', ']', '\\', '`', '-', '='];

/// For every installed keyboard layout that is not Latin on the punctuation
/// keys: (US character, what the same physical key reports there). Letters
/// and digits need nothing: GPUI already reports them by position (Windows
/// virtual keys, xkb keycodes on Linux).
#[cfg(windows)]
fn layout_keys() -> Vec<Vec<(char, String)>> {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let vk = |c: char| match c {
        ',' => VK_OEM_COMMA,
        '.' => VK_OEM_PERIOD,
        '/' => VK_OEM_2,
        ';' => VK_OEM_1,
        '\'' => VK_OEM_7,
        '[' => VK_OEM_4,
        ']' => VK_OEM_6,
        '\\' => VK_OEM_5,
        '`' => VK_OEM_3,
        '-' => VK_OEM_MINUS,
        _ => VK_OEM_PLUS,
    };
    let count = unsafe { GetKeyboardLayoutList(None) }.max(0) as usize;
    let mut list = vec![HKL::default(); count];
    let got = unsafe { GetKeyboardLayoutList(Some(&mut list)) }.max(0) as usize;
    list.truncate(got);
    let mut out: Vec<Vec<(char, String)>> = Vec::new();
    for hkl in list {
        let map: Vec<(char, String)> = PUNCT
            .iter()
            .filter_map(|&c| {
                let code = unsafe { MapVirtualKeyExW(vk(c).0 as u32, MAPVK_VK_TO_CHAR, Some(hkl)) } & 0xFFFF;
                // Same conversion as GPUI's keystroke: ASCII lowercase only.
                let key = char::from_u32(code)?.to_ascii_lowercase();
                (key != c && !key.is_ascii()).then(|| (c, key.to_string()))
            })
            .collect();
        if !map.is_empty() && !out.contains(&map) {
            out.push(map);
        }
    }
    out
}

#[cfg(not(windows))]
fn layout_keys() -> Vec<Vec<(char, String)>> {
    // xkb: GPUI maps non-Latin characters back to the US key of the same
    // keycode (`guess_ascii`), punctuation included.
    Vec::new()
}

/// The key of one keystroke text ("ctrl-shift-," -> ("ctrl-shift-", ",")).
fn split_key(stroke: &str) -> (&str, &str) {
    if stroke.len() > 1 && stroke.ends_with('-') && !stroke.ends_with("--") {
        return (stroke, "");
    }
    if stroke.len() > 1 && stroke.ends_with("--") {
        return (&stroke[..stroke.len() - 1], "-");
    }
    match stroke.rfind('-') {
        Some(i) if i + 1 < stroke.len() => (&stroke[..=i], &stroke[i + 1..]),
        _ => ("", stroke),
    }
}

/// `binding` spelled for each layout of `layouts` where one of its keys
/// reports another character; empty when nothing differs.
fn layout_aliases(binding: &str, layouts: &[Vec<(char, String)>]) -> Vec<String> {
    let mut out = Vec::new();
    for map in layouts {
        let mut changed = false;
        let strokes: Vec<String> = binding
            .split_whitespace()
            .map(|stroke| {
                let (mods, key) = split_key(stroke);
                let mut chars = key.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => match map.iter().find(|(us, _)| *us == c) {
                        Some((_, other)) => {
                            changed = true;
                            format!("{mods}{other}")
                        }
                        None => stroke.to_string(),
                    },
                    _ => stroke.to_string(),
                }
            })
            .collect();
        let alias = strokes.join(" ");
        if changed && !out.contains(&alias) {
            out.push(alias);
        }
    }
    out
}

fn effective(km: &Keymap, def: &ActionDef) -> Vec<String> {
    match km.overrides.get(def.id) {
        Some(keys) => keys.clone(),
        None => def.defaults.iter().map(|k| k.to_string()).collect(),
    }
}

/// (id, label, group, keys, is customized) for every command.
pub fn rows(cx: &App) -> Vec<(&'static str, &'static str, &'static str, Vec<String>, bool)> {
    let km = cx.global::<Keymap>();
    km.defs
        .iter()
        .map(|d| (d.id, crate::i18n::tr(d.label), d.group, effective(km, d), km.overrides.contains_key(d.id)))
        .collect()
}

pub fn keys(id: &str, cx: &App) -> Vec<String> {
    let km = cx.global::<Keymap>();
    km.defs.iter().find(|d| d.id == id).map(|d| effective(km, d)).unwrap_or_default()
}

/// "Ctrl+R" style label of the first key of `id`, for tooltips.
pub fn shortcut(id: &str, cx: &App) -> String {
    keys(id, cx).first().map(|k| display(k)).unwrap_or_default()
}

/// True when two keymap context strings can be active simultaneously (e.g.
/// `Workspace` overlaps with `Workspace && !Input` and `FilePane && !Input`).
fn contexts_overlap(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    matches!(
        (a, b),
        (WS, WS_NO_INPUT | PANE)
            | (WS_NO_INPUT, WS | PANE)
            | (PANE, WS | WS_NO_INPUT)
    )
}

/// Sets the keys of `id`, applies them and saves the file. Returns the labels
/// of commands in overlapping contexts that lost a key to this one.
pub fn set(id: &str, keys: Vec<String>, cx: &mut App) -> Vec<&'static str> {
    let mut taken_from = Vec::new();
    {
        let km = cx.global::<Keymap>();
        let Some(def) = km.defs.iter().find(|d| d.id == id) else { return taken_from };
        let context = def.context;
        // A key does one thing per overlapping context: take it away from others.
        let mut changes: Vec<(&'static str, Vec<String>)> = Vec::new();
        for other in km.defs.iter().filter(|d| d.id != id && contexts_overlap(d.context, context)) {
            let current = effective(km, other);
            let kept: Vec<String> = current.iter().filter(|k| !keys.contains(k)).cloned().collect();
            if kept.len() != current.len() {
                taken_from.push(crate::i18n::tr(other.label));
                changes.push((other.id, kept));
            }
        }
        changes.push((def.id, keys));
        let defaults: Vec<(&'static str, Vec<String>)> = km
            .defs
            .iter()
            .map(|d| (d.id, d.defaults.iter().map(|k| k.to_string()).collect()))
            .collect();
        let km = cx.global_mut::<Keymap>();
        for (cid, new_keys) in changes {
            let is_default = defaults.iter().any(|(did, dk)| *did == cid && *dk == new_keys);
            if is_default {
                km.overrides.remove(cid);
            } else {
                km.overrides.insert(cid.to_string(), new_keys);
            }
        }
    }
    save(cx);
    apply(cx);
    taken_from
}

pub fn reset(id: &str, cx: &mut App) {
    let defaults: Option<Vec<String>> = cx
        .global::<Keymap>()
        .defs
        .iter()
        .find(|d| d.id == id)
        .map(|d| d.defaults.iter().map(|k| k.to_string()).collect());
    if let Some(defaults) = defaults {
        let _ = set(id, defaults, cx);
    }
}

pub fn reset_all(cx: &mut App) {
    cx.global_mut::<Keymap>().overrides.clear();
    save(cx);
    apply(cx);
}

fn save(cx: &App) {
    let overrides = &cx.global::<Keymap>().overrides;
    let Some(path) = file() else { return };
    crate::util::write_json_later(&path, overrides);
}

/// The binding string of a pressed key ("ctrl-shift-n"), or None for a lone
/// modifier.
pub fn keystroke_string(ks: &Keystroke) -> Option<String> {
    if ks.is_modifier_key() {
        return None;
    }
    let m = &ks.modifiers;
    let mut s = String::new();
    let platform = if cfg!(target_os = "macos") { "cmd" } else { "win" };
    for (on, name) in [(m.control, "ctrl"), (m.alt, "alt"), (m.shift, "shift"), (m.platform, platform), (m.function, "fn")] {
        if on {
            s.push_str(name);
            s.push('-');
        }
    }
    s.push_str(&ks.key);
    Some(s)
}

/// Human label for a binding string: "ctrl-shift-n" → "Ctrl+Shift+N".
pub fn display(key: &str) -> String {
    let mut rest = key;
    let mut parts: Vec<String> = Vec::new();
    // Strip modifier prefixes; what is left is the key itself (which may be
    // "-", as in "ctrl--").
    'outer: loop {
        for (prefix, name) in [
            ("ctrl-", "Ctrl"),
            ("alt-", "Alt"),
            ("shift-", "Shift"),
            ("win-", "Win"),
            ("super-", "Win"),
            ("cmd-", if cfg!(target_os = "macos") { "Cmd" } else { "Win" }),
            ("fn-", "Fn"),
        ] {
            if rest.len() > prefix.len() && rest.starts_with(prefix) {
                parts.push(name.to_string());
                rest = &rest[prefix.len()..];
                continue 'outer;
            }
        }
        break;
    }
    let named = match rest {
        "enter" => "Enter",
        "escape" => "Esc",
        "backspace" => "Backspace",
        "delete" => "Del",
        "insert" => "Ins",
        "tab" => "Tab",
        "space" => "Space",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PgUp",
        "pagedown" => "PgDn",
        "up" => "↑",
        "down" => "↓",
        "left" => "←",
        "right" => "→",
        "menu" => "Menu",
        other => {
            parts.push(other.to_uppercase());
            return parts.join("+");
        }
    };
    parts.push(named.to_string());
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use super::{
        ActionDef, clean_overrides, contexts_overlap, display, layout_aliases, load_overrides_from,
        split_key,
    };

    #[test]
    fn redo_supports_ctrl_y_and_ctrl_shift_z() {
        let defs = super::actions();
        let redo = defs.iter().find(|a| a.id == "Redo").unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(redo.defaults, ["cmd-shift-z"]);
        } else {
            assert_eq!(redo.defaults, ["ctrl-shift-z", "ctrl-y"]);
        }
    }

    #[test]
    fn copy_and_paste_include_insert_bindings_off_macos() {
        let defs = super::actions();
        let copy = defs.iter().find(|a| a.id == "CopyFiles").unwrap();
        let paste = defs.iter().find(|a| a.id == "PasteFiles").unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(copy.defaults, ["cmd-c"]);
            assert_eq!(paste.defaults, ["cmd-v"]);
        } else {
            assert!(copy.defaults.contains(&"ctrl-c") && copy.defaults.contains(&"ctrl-insert"));
            assert!(paste.defaults.contains(&"ctrl-v") && paste.defaults.contains(&"shift-insert"));
        }
    }

    #[test]
    fn corrupt_keymap_json_is_backed_up_before_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keymap.json");
        std::fs::write(&file, "{not json").unwrap();
        let overrides = load_overrides_from(&file);
        assert!(overrides.is_empty());
        assert!(!file.exists(), "broken keymap must be moved aside");
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("keymap.json.corrupt-"))
            .count();
        assert_eq!(backups, 1);
    }

    #[test]
    fn unreadable_keymap_json_is_marked_and_never_overwritten_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keymap.json");
        let original = [0xff, 0xfe, 0x80];
        std::fs::write(&file, original).unwrap();

        let overrides = load_overrides_from(&file);
        assert!(overrides.is_empty());
        assert!(folderfox_core::config::is_unreadable(&file));
        assert_eq!(std::fs::read(&file).unwrap(), original);
        assert!(crate::util::write_json_atomic(&file, &overrides, false).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), original);
        folderfox_core::config::clear_unreadable(&file);
    }

    #[test]
    fn default_shortcuts_do_not_collide_in_overlapping_contexts() {
        let defs = super::actions();
        let mut seen: Vec<(String, &'static str, &'static str)> = Vec::new();
        for def in &defs {
            for key in def.defaults {
                let key = key.to_ascii_lowercase();
                for (prev_key, prev_id, prev_ctx) in &seen {
                    assert!(
                        *prev_key != key || !contexts_overlap(def.context, prev_ctx),
                        "{key} is bound to both {prev_id} ({prev_ctx}) and {} ({})",
                        def.id,
                        def.context
                    );
                }
                seen.push((key, def.id, def.context));
            }
        }
    }

    #[test]
    fn invalid_override_keys_do_not_turn_into_unbind() {
        let defs = super::actions();
        let mut overrides = std::collections::BTreeMap::new();
        overrides.insert("Refresh".to_string(), vec!["bogus".to_string()]);
        overrides.insert("ToggleHidden".to_string(), Vec::new());
        overrides.insert("Rename".to_string(), vec!["f2".to_string(), "bogus".to_string()]);
        overrides.insert("Missing".to_string(), vec!["f9".to_string()]);
        clean_overrides(&defs, &mut overrides, |_: &ActionDef, key| key != "bogus");
        assert!(!overrides.contains_key("Refresh"));
        assert!(overrides.get("ToggleHidden").is_some_and(Vec::is_empty));
        assert_eq!(overrides.get("Rename").map(Vec::as_slice), Some(&["f2".to_string()][..]));
        assert!(!overrides.contains_key("Missing"));
    }

    #[test]
    fn punctuation_keys_get_layout_spellings() {
        assert_eq!(split_key("ctrl--"), ("ctrl-", "-"));
        assert_eq!(split_key("ctrl-shift-,"), ("ctrl-shift-", ","));
        assert_eq!(split_key("f5"), ("", "f5"));
        let ru = vec![vec![(',', "б".to_string()), ('`', "ё".to_string())]];
        assert_eq!(layout_aliases("ctrl-,", &ru), ["ctrl-б"]);
        assert_eq!(layout_aliases("ctrl-k ctrl-`", &ru), ["ctrl-k ctrl-ё"]);
        assert!(layout_aliases("ctrl-c", &ru).is_empty());
        assert!(layout_aliases("ctrl--", &ru).is_empty());
    }

    #[test]
    fn labels() {
        assert_eq!(display("ctrl-shift-n"), "Ctrl+Shift+N");
        assert_eq!(display("alt-left"), "Alt+←");
        assert_eq!(display("ctrl--"), "Ctrl+-");
        assert_eq!(display("ctrl-\\"), "Ctrl+\\");
        assert_eq!(display("f5"), "F5");
    }

    #[test]
    fn pane_and_undo_bindings_exclude_input_context() {
        let defs = super::actions();
        for id in [
            "GoUp",
            "DeleteToTrash",
            "Undo",
            "Redo",
            "SelectAll",
            "CopyFiles",
            "CutFiles",
            "PasteFiles",
            "SwitchSide",
        ] {
            let def = defs.iter().find(|a| a.id == id).unwrap_or_else(|| panic!("missing action {id}"));
            assert!(
                def.context.contains("!Input"),
                "action {id} must exclude Input context, got {:?}",
                def.context
            );
        }
    }

    #[test]
    fn macos_defaults_are_complete_and_collision_free() {
        let mut defs = super::actions();
        for def in &mut defs {
            if let Some(mac) = super::macos_defaults_for(def.id) {
                def.defaults = mac;
            }
        }
        let mut seen: Vec<(String, &'static str, &'static str)> = Vec::new();
        for def in &defs {
            for key in def.defaults {
                let key = key.to_ascii_lowercase();
                for (prev_key, prev_id, prev_ctx) in &seen {
                    assert!(
                        *prev_key != key || !contexts_overlap(def.context, prev_ctx),
                        "macOS {key} is bound to both {prev_id} ({prev_ctx}) and {} ({})",
                        def.id,
                        def.context
                    );
                }
                seen.push((key, def.id, def.context));
            }
        }
        for (id, expected) in [
            ("CopyFiles", "cmd-c"),
            ("PasteFiles", "cmd-v"),
            ("CutFiles", "cmd-x"),
            ("SelectAll", "cmd-a"),
            ("Undo", "cmd-z"),
            ("Redo", "cmd-shift-z"),
            ("CloseTab", "cmd-w"),
            ("NewTab", "cmd-t"),
            ("FocusFilter", "cmd-f"),
            ("FocusSearch", "cmd-e"),
            ("FocusAddress", "cmd-l"),
            ("NewWindow", "cmd-n"),
            ("OpenSettings", "cmd-,"),
            ("DeleteToTrash", "cmd-backspace"),
        ] {
            let def = defs.iter().find(|d| d.id == id).unwrap();
            assert!(
                def.defaults.contains(&expected),
                "macOS action {id} missing {expected}, got {:?}",
                def.defaults
            );
        }
    }

    #[test]
    fn overlapping_contexts_detect_workspace_vs_pane_collisions() {
        assert!(contexts_overlap(super::WS, super::PANE));
        assert!(contexts_overlap(super::PANE, super::WS));
        assert!(contexts_overlap(super::WS, super::WS_NO_INPUT));
        assert!(contexts_overlap(super::PANE, super::WS_NO_INPUT));
        assert!(!contexts_overlap("AddressBar", super::PANE));
    }

    #[gpui_kit::test]
    fn backspace_in_focused_input_does_not_trigger_go_up(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::input::{Input, InputState};
        use gpui_kit::*;
        use std::cell::Cell;
        use std::rc::Rc;

        crate::test_support::init_app(cx);
        let go_up_fired = Rc::new(Cell::new(false));
        let flag = go_up_fired.clone();

        struct InputInsidePane {
            input: Entity<InputState>,
            go_up_fired: Rc<Cell<bool>>,
        }

        impl Render for InputInsidePane {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let flag = self.go_up_fired.clone();
                div()
                    .key_context("FilePane")
                    .on_action(move |_: &crate::pane::GoUp, _w, _cx| {
                        flag.set(true);
                    })
                    .child(Input::new(&self.input))
            }
        }

        let (view, vcx) = cx.add_window_view(|window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            input.update(cx, |s, cx| {
                s.set_value("hello", window, cx);
                s.focus(window, cx);
            });
            InputInsidePane { input, go_up_fired: flag }
        });

        vcx.run_until_parked();
        vcx.simulate_keystrokes("end backspace");
        vcx.run_until_parked();

        assert!(!go_up_fired.get(), "GoUp must not fire when Input is focused");
        let value = view.read_with(vcx, |v, cx| v.input.read(cx).value().to_string());
        assert_eq!(value, "hell", "Backspace must delete a character inside the focused Input");
    }
}
