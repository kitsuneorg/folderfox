//! Own context menu of a file pane, drawn inside the main window, laid out
//! like the Windows 11 one: a strip of the everyday commands (cut, copy,
//! paste, rename, delete) as icons on top, then short groups with an icon on
//! every row: open, path and conversions, organize and share, properties.
//! Items bound to pane actions show their key hints and dispatch through the
//! pane's focus handle; the rest call the pane directly. Only rows that apply
//! to the selection are shown.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::apps::DesktopApp;
use crate::commands::{self, CommandCtx};
use crate::i18n::{tr, trf};
use crate::ops::LinkKind;
use crate::settings::{General, UiConfig};
use crate::pane::{
    AddToShelf, CopyFiles, CopyNames, CopyPath, DuplicateFiles, MoveToNewFolder, OpenInNewWindow, CreateArchive, CutFiles,
    DeletePermanently, DeleteToTrash, ExtractHere, ExtractToFolder, FilePane, NewFolder, Open, OpenTagPicker, PasteFiles,
    QuickLook, Refresh, Rename, RotateImageCcw, RotateImageCw, ShowProperties, ToggleHidden,
};
use crate::workspace::{FindDuplicates, OpenDiskUsage, OpenLocalSend, OpenTerminal, Redo, Undo};

/// What the menu is for; computed off the UI thread (MIME lookup, link probing).
#[derive(Clone, Default)]
pub struct Spec {
    /// The folder shown, when it is one on disk.
    pub here: Option<PathBuf>,
    /// Selected items; empty = the folder background.
    pub selection: Vec<PathBuf>,
    /// Applications for "Open with" (empty = no submenu).
    pub apps: Vec<DesktopApp>,
    /// Every installed application, for "Another application" (Linux).
    pub all_apps: Vec<DesktopApp>,
    /// Icons of `apps` by `DesktopApp::icon`.
    pub app_icons: HashMap<String, Arc<RenderImage>>,
    /// Installed code editors discovered on the system (VS Code, Cursor, Zed, Notepad++...).
    pub editors: Vec<(String, PathBuf)>,
    /// Link kinds possible from the selection into the current folder.
    pub links: Vec<LinkKind>,
    pub show_hidden: bool,
    /// The selection can be packed into a new archive (plain files on disk).
    pub pack: bool,
    /// Every selected item is an archive file.
    pub archives: bool,
    /// Files can be created here (a folder on disk) and the templates found.
    pub new_files: bool,
    pub templates: Vec<PathBuf>,
    /// The pane shows search results (items from many folders).
    pub in_search: bool,
    /// The pane shows the Recycle Bin.
    pub trash: bool,
    /// One file inside a git repository.
    pub git: bool,
    /// Selected items that are folders (probed off the UI thread).
    pub selection_dirs: usize,
    /// Whether the first selected item is a link or shortcut.
    pub first_is_link: bool,
    /// Whether the first selected item is a regular file.
    pub first_is_file: bool,
    /// Selection lives inside a Windows Cloud Files sync root (OneDrive, etc.).
    pub cloud_sync: bool,
}

/// Whether command `id` is enabled in `ctx` according to the shared availability table.
fn enabled(id: &str, ctx: &CommandCtx) -> bool {
    commands::availability(id, ctx).is_enabled()
}

/// A menu row of an application: its icon and name.
fn app_item(app: &DesktopApp, icons: &HashMap<String, Arc<RenderImage>>) -> PopupMenuItem {
    let (name, icon) = (SharedString::from(app.name.clone()), icons.get(&app.icon).cloned());
    PopupMenuItem::element(move |_, cx| {
        let size = crate::ui::s(16.);
        h_flex()
            .gap_2()
            .child(match &icon {
                Some(i) => img(i.clone()).size(size).flex_shrink_0().into_any_element(),
                None => Icon::new(Lucide::AppWindow).size(size).text_color(cx.theme().muted_foreground).into_any_element(),
            })
            .child(name.clone())
    })
}

fn link_label(kind: LinkKind) -> String {
    match kind {
        LinkKind::Symbolic => tr("Символическая ссылка"),
        LinkKind::Hard => tr("Жёсткая ссылка"),
        LinkKind::Reflink => tr("Reflink (копия-клон)"),
    }
    .to_string()
}

/// Whether `path` is a raster image that supports 90° rotation.
pub fn is_rotatable_image(path: &std::path::Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "bmp" | "tif" | "tiff" | "gif"
    )
}

/// A row that calls the pane directly (no bound action).
fn pane_item(
    label: impl Into<SharedString>,
    icon: Lucide,
    pane: &WeakEntity<FilePane>,
    f: impl Fn(&mut FilePane, &mut Window, &mut Context<FilePane>) + 'static,
) -> PopupMenuItem {
    let pane = pane.clone();
    PopupMenuItem::new(label).icon(icon).on_click(move |_, window, cx| {
        let _ = pane.update(cx, |p, cx| f(p, window, cx));
    })
}

/// One button of the icon strip on top of the menu.
struct StripButton {
    icon: Lucide,
    label: SharedString,
    action: Box<dyn Action>,
    enabled: bool,
}

fn strip(icon: Lucide, label: &'static str, action: Box<dyn Action>, enabled: bool) -> StripButton {
    StripButton { icon, label: tr(label).into(), action, enabled }
}

/// The strip of everyday commands as icons with a short caption. The menu
/// row is one item: the button under the pointer is remembered on mouse
/// down and its action runs when the row is clicked (the menu then closes
/// as after any item).
fn action_strip(buttons: Vec<StripButton>, focus: FocusHandle) -> PopupMenuItem {
    let chosen: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
    let actions: Rc<Vec<Box<dyn Action>>> = Rc::new(buttons.iter().map(|b| b.action.boxed_clone()).collect());
    let looks: Rc<Vec<(Lucide, SharedString, bool)>> =
        Rc::new(buttons.into_iter().map(|b| (b.icon, b.label, b.enabled)).collect());
    let pick = chosen.clone();
    PopupMenuItem::element(move |_, cx| {
        let (hover, muted) = (cx.theme().secondary, cx.theme().muted_foreground);
        let mut row = h_flex().w_full().gap_0p5().py_0p5();
        for (i, (icon, label, enabled)) in looks.iter().enumerate() {
            let pick = pick.clone();
            row = row.child(
                v_flex()
                    .id(("menu-strip", i))
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .debug_selector(move || format!("menu-strip-{i}"))
                    // The caption may be cut in a narrow menu: whole on hover.
                    .tooltip({
                        let label = label.clone();
                        move |window, cx| gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx)
                    })
                    // Give longer commands room before sharing leftover space.
                    .flex_auto()
                    .min_w_0()
                    .items_center()
                    .gap_0p5()
                    .py_1()
                    .rounded_md()
                    .when(*enabled, |d| {
                        d.cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_mouse_down(MouseButton::Left, move |_, _, _| pick.set(Some(i)))
                    })
                    .when(!*enabled, |d| d.opacity(0.35))
                    .child(Icon::new(*icon).small())
                    .child(div().max_w_full().text_size(crate::ui::s(10.5)).whitespace_nowrap().overflow_hidden().text_ellipsis().text_color(muted).child(label.clone())),
            );
        }
        // Forget the previous choice first. Capture phase: a bubbling handler
        // here would run after the button's own and wipe its choice.
        let reset = pick.clone();
        div().w_full().capture_any_mouse_down(move |_, _, _| reset.set(None)).child(row)
    })
    .on_click(move |_, window, cx| {
        if let Some(i) = chosen.take() {
            focus.focus(window, cx);
            window.dispatch_action(actions[i].boxed_clone(), cx);
        }
    })
}

/// Builds the popup for `spec`. `ctx` is the live pane's command snapshot
/// (computed by the caller from `&FilePane`, never via entity re-borrow),
/// `focus` is the pane's focus handle (target of the actions), `pane` receives
/// the non-action commands.
pub fn build(
    spec: Spec,
    ctx: CommandCtx,
    pane: WeakEntity<FilePane>,
    focus: FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<PopupMenu> {
    build_filtered(spec, "", ctx, pane, focus, window, cx)
}

/// Builds the popup for `spec`, optionally filtering rows by `filter` (type-to-search).
pub fn build_filtered(
    spec: Spec,
    filter: &str,
    ctx: CommandCtx,
    pane: WeakEntity<FilePane>,
    focus: FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<PopupMenu> {
    let g = General::get(cx);
    let query = filter.trim().to_string();
    PopupMenu::build(window, cx, move |mut menu, window, cx| {
        let width = if !spec.selection.is_empty() && !spec.trash && query.is_empty() { 364. } else { 320. };
        let room = (window.viewport_size().width - crate::ui::s(16.)).max(px(0.));
        // PopupMenu defaults to half the window. Reserve room for the
        // popup margins but let scaled rows use the full client area.
        let height = (window.viewport_size().height - crate::ui::s(32.)).max(px(1.));
        menu = menu.action_context(focus.clone()).min_w(crate::ui::s(width).min(room))
            .scrollable(true).max_h(height);
        if !query.is_empty() {
            let q_disp = query.clone();
            menu = menu
                .item(PopupMenuItem::element(move |_, cx| {
                    h_flex()
                        .gap_2()
                        .items_center()
                        .w_full()
                        .child(Icon::new(Lucide::Search).size(crate::ui::s(13.)).text_color(cx.theme().primary))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(q_disp.clone()),
                        )
                }))
                .separator();
        }
        if spec.trash {
            trash_menu(menu, &spec, &pane, &ctx)
        } else if spec.selection.is_empty() {
            background_menu(menu, &spec, &g, &pane, focus.clone(), &query, window, cx, &ctx)
        } else {
            selection_menu(menu, &spec, &g, &pane, focus.clone(), &query, window, cx, &ctx)
        }
    })
}

/// Returns true if menu row `id` matches the user's type-to-filter `query` (RU, EN, or id).
pub(crate) fn row_matches_filter(id: &str, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    if id.to_lowercase().contains(&q) {
        return true;
    }
    if let Some((_, ru, _, _)) = ROWS.iter().find(|r| r.0 == id) {
        if ru.to_lowercase().contains(&q) || tr(ru).to_lowercase().contains(&q) {
            return true;
        }
    }
    false
}

/// The menu of the Recycle Bin: nothing but restoring and deleting works there.
fn trash_menu(menu: PopupMenu, spec: &Spec, pane: &WeakEntity<FilePane>, ctx: &CommandCtx) -> PopupMenu {
    let menu = if spec.selection.is_empty() {
        menu.item(pane_item(tr("Восстановить всё"), Lucide::Undo2, pane, |p, w, cx| p.trash_restore(true, w, cx)))
            .item(pane_item(tr("Очистить корзину"), Lucide::Trash, pane, |p, w, cx| p.trash_empty(w, cx)))
    } else {
        let mut menu = menu
            .item(pane_item(tr("Восстановить"), Lucide::Undo2, pane, |p, w, cx| p.trash_restore(false, w, cx)));
        if enabled("Open", ctx) {
            menu = menu.item(pane_item(tr("Открыть"), Lucide::FolderOpen, pane, |p, w, cx| p.on_open(&Open, w, cx)));
        }
        if enabled("DeletePermanently", ctx) {
            menu = menu.separator().item(pane_item(tr("Удалить навсегда"), Lucide::Trash, pane, |p, w, cx| {
                p.on_delete_permanently(&DeletePermanently, w, cx)
            }));
        }
        menu
    };
    menu.separator().menu_with_icon(tr("Обновить"), Lucide::RefreshCw, Box::new(Refresh))
}

type Add = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// Where a row of the menu goes, as chosen in the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Menu,
    /// The "More" submenu at the end.
    More,
    Hidden,
}

impl Place {
    pub const ALL: [Place; 3] = [Place::Menu, Place::More, Place::Hidden];

    pub fn key(self) -> &'static str {
        match self {
            Place::Menu => "menu",
            Place::More => "more",
            Place::Hidden => "hidden",
        }
    }
}

/// Switch of a feature that is nothing but a menu row.
type Flag = fn(&mut UiConfig) -> &mut bool;

/// The rows that can be moved or hidden: id, label, switch, only on Windows.
/// "Open", deleting for good and the strip on top always stay.
pub const ROWS: [(&str, &str, Option<Flag>, bool); 34] = [
    ("new-tab", "Открыть в новой вкладке", None, false),
    ("other-pane", "Открыть в другой панели", None, false),
    ("new-window", "Открыть в новом окне", None, false),
    ("quick-look", "Быстрый просмотр", None, false),
    ("open-with", "Открыть с помощью", None, false),
    ("editor", "Открыть в редакторе", None, false),
    ("change-owner", "Сменить владельца…", None, true),
    ("mount-image", "Подключить образ только для чтения", None, true),
    ("unmount-image", "Отключить образ", None, true),
    ("run-as", "Запуск от имени администратора", Some(|u| &mut u.feat_run_as_admin), true),
    ("location", "Расположение файла", Some(|u| &mut u.feat_open_location), false),
    ("copy-path", "Копировать путь", None, false),
    ("copy-names", "Копировать имена", None, false),
    ("link", "Создать ссылку", None, false),
    ("extract", "Распаковать", None, false),
    ("pack", "Создать архив…", None, false),
    ("convert", "Конвертировать в", Some(|u| &mut u.feat_convert), false),
    ("rotate", "Повернуть фото", None, false),
    ("duplicate", "Дублировать", None, false),
    ("move-to-new-folder", "Новая папка из выделения…", None, false),
    ("tags", "Цветные теги…", None, false),
    ("shelf", "Добавить на Полку", None, false),
    ("localsend", "Отправить через LocalSend…", None, false),
    ("pin-start", "Закрепить в меню «Пуск»", Some(|u| &mut u.feat_pin_start), true),
    ("disk-usage", "Анализ диска", None, false),
    ("git-log", "История файла в Git", None, false),
    ("git-blame", "Авторы строк", None, false),
    ("new-folder", "Новая папка", None, false),
    ("new-file", "Новый файл", Some(|u| &mut u.feat_new_file), false),
    ("terminal", "Терминал здесь", None, false),
    ("dupes", "Найти дубликаты…", None, false),
    ("hidden-files", "Скрытые файлы", None, false),
    ("properties", "Свойства", None, false),
    ("system", "Показать дополнительные параметры", None, true),
];

/// Rows tucked into "More" by default so the main context menu stays compact
/// without scrolling; users can still pin any of them back to the top level.
pub fn default_place(id: &str) -> Place {
    match id {
        "copy-names"
        | "duplicate"
        | "move-to-new-folder"
        | "convert"
        | "rotate"
        | "shelf"
        | "localsend"
        | "git-log"
        | "git-blame"
        | "change-owner"
        | "pin-start"
        | "dupes" => Place::More,
        _ => Place::Menu,
    }
}

/// Where row `id` goes.
pub fn place(g: &General, id: &str) -> Place {
    if let Some((_, _, Some(flag), _)) = ROWS.iter().find(|r| r.0 == id)
        && !*flag(&mut g.ui.clone())
    {
        return Place::Hidden;
    }
    let key = g.menu_rows.get(id).map(String::as_str);
    // Hidden here and its switch turned on elsewhere since: the switch wins.
    if key == Some("hidden") && ROWS.iter().any(|r| r.0 == id && r.2.is_some()) {
        return default_place(id);
    }
    Place::ALL
        .into_iter()
        .find(|p| Some(p.key()) == key)
        .unwrap_or_else(|| default_place(id))
}

pub fn set_place(g: &mut General, id: &str, to: Place) {
    if let Some((_, _, Some(flag), _)) = ROWS.iter().find(|r| r.0 == id) {
        *flag(&mut g.ui) = to != Place::Hidden;
    }
    if to == default_place(id) {
        g.menu_rows.remove(id);
    } else {
        g.menu_rows.insert(id.into(), to.key().into());
    }
}

/// The rows of a menu in groups; `show` lays them out as the settings say.
#[derive(Default)]
struct Rows {
    groups: Vec<Vec<(SharedString, Add)>>,
}

impl Rows {
    fn group(&mut self) {
        self.groups.push(Vec::new());
    }

    fn put(
        &mut self,
        id: impl Into<SharedString>,
        add: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) {
        if self.groups.is_empty() {
            self.group();
        }
        if let Some(last) = self.groups.last_mut() {
            last.push((id.into(), Rc::new(add)));
        }
    }

    fn action(&mut self, id: &'static str, label: &'static str, icon: Lucide, action: impl Action) {
        let action: Box<dyn Action> = Box::new(action);
        self.put(id, move |m, _, _| m.menu_with_icon(tr(label), icon, action.boxed_clone()));
    }

    fn pane(
        &mut self,
        id: &'static str,
        label: impl Into<SharedString>,
        icon: Lucide,
        pane: &WeakEntity<FilePane>,
        f: impl Fn(&mut FilePane, &mut Window, &mut Context<FilePane>) + 'static,
    ) {
        let (label, pane, f) = (label.into(), pane.clone(), Rc::new(f));
        self.put(id, move |m, _, _| {
            let f = f.clone();
            m.item(pane_item(label.clone(), icon, &pane, move |p, w, cx| f(p, w, cx)))
        });
    }

    fn show(
        self,
        mut menu: PopupMenu,
        g: &General,
        filter: &str,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        if !filter.is_empty() {
            let mut matched = 0usize;
            for group in self.groups {
                for (id, add) in group {
                    if place(g, &id) == Place::Hidden {
                        continue;
                    }
                    if row_matches_filter(&id, filter) {
                        menu = add(menu, window, cx);
                        matched += 1;
                    }
                }
            }
            if matched == 0 {
                menu = menu.item(PopupMenuItem::element(|_, cx| {
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("Ничего не найдено"))
                }));
            }
            return menu;
        }
        let mut more: Vec<Add> = Vec::new();
        let mut system = None;
        for group in self.groups {
            let mut first = true;
            for (id, add) in group {
                match place(g, &id) {
                    Place::Hidden => {}
                    Place::More => more.push(add),
                    // Last of all, next to "More".
                    Place::Menu if id == "system" => system = Some(add),
                    Place::Menu => {
                        if std::mem::take(&mut first) {
                            menu = menu.separator();
                        }
                        menu = add(menu, window, cx);
                    }
                }
            }
        }
        if !more.is_empty() || system.is_some() {
            menu = menu.separator();
        }
        if !more.is_empty() {
            menu = menu.submenu_with_icon(Some(Lucide::CirclePlus.into()), tr("Ещё"), window, cx, move |sub, window, cx| {
                more.iter().fold(sub, |sub, add| add(sub, window, cx))
            });
        }
        match system {
            Some(add) => add(menu, window, cx),
            None => menu,
        }
    }
}

/// "Show more options": the menu of Windows itself, last as in Explorer.
fn system_row(rows: &mut Rows, pane: &WeakEntity<FilePane>, background: bool) {
    if cfg!(windows) {
        rows.pane("system", tr("Показать дополнительные параметры"), Lucide::Ellipsis, pane, move |p, w, cx| {
            p.show_system_menu(background, w, cx)
        });
    }
}

/// Actions of the plugins for this place.
fn plugin_rows(rows: &mut Rows, g: &General, at: folderfox_plugin::Place, here: &Option<PathBuf>, files: &[PathBuf]) {
    for offered in crate::plugins_ui::actions(g, at, files) {
        let (here, files) = (here.clone(), files.to_vec());
        rows.put(offered.row(), move |m, _, _| {
            let (offered, here, files) = (offered.clone(), here.clone(), files.clone());
            m.item(PopupMenuItem::new(offered.label.clone()).icon(Lucide::Puzzle).on_click(move |_, window, cx| {
                crate::plugins_ui::run(offered.clone(), here.clone(), files.clone(), window, cx)
            }))
        });
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CustomActionGroup {
    Flat(crate::custom_actions_ui::ActionEntry),
    Submenu {
        name: String,
        entries: Vec<crate::custom_actions_ui::ActionEntry>,
    },
}

/// Groups custom actions with a non-empty `submenu` into named submenus while
/// keeping actions without a submenu flat at the top level. Preserves order of
/// first appearance.
pub(crate) fn group_custom_actions(
    entries: Vec<crate::custom_actions_ui::ActionEntry>,
) -> Vec<CustomActionGroup> {
    let mut out: Vec<CustomActionGroup> = Vec::new();
    let mut submenus: HashMap<String, usize> = HashMap::new();
    for entry in entries {
        let sub_name = entry
            .submenu
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        match sub_name {
            Some(name) => {
                if let Some(&idx) = submenus.get(&name) {
                    if let CustomActionGroup::Submenu { entries, .. } = &mut out[idx] {
                        entries.push(entry);
                    }
                } else {
                    let idx = out.len();
                    submenus.insert(name.clone(), idx);
                    out.push(CustomActionGroup::Submenu { name, entries: vec![entry] });
                }
            }
            None => out.push(CustomActionGroup::Flat(entry)),
        }
    }
    out
}

/// User-defined custom actions matching the selection.
fn custom_action_rows(rows: &mut Rows, files: &[PathBuf], selection_dirs: usize) {
    if files.is_empty() {
        return;
    }
    let entries = crate::custom_actions_ui::matching_entries_for_selection(files, selection_dirs);
    if entries.is_empty() {
        return;
    }
    rows.group();
    for group in group_custom_actions(entries) {
        let targets = files.to_vec();
        match group {
            CustomActionGroup::Flat(entry) => {
                let id = entry.label.clone();
                rows.put(id, move |menu, _, _| {
                    let (entry, targets) = (entry.clone(), targets.clone());
                    let label = entry.label.clone();
                    menu.item(PopupMenuItem::new(label).icon(Lucide::Terminal).on_click(
                        move |_, window, cx| {
                            let (entry, targets) = (entry.clone(), targets.clone());
                            window.defer(cx, move |window, cx| {
                                crate::custom_actions_ui::run_entry(&entry, targets, window, cx);
                            });
                        },
                    ))
                });
            }
            CustomActionGroup::Submenu { name, entries } => {
                let id = name.clone();
                rows.put(id, move |menu, window, cx| {
                    let (name, entries, targets) = (name.clone(), entries.clone(), targets.clone());
                    menu.submenu_with_icon(
                        Some(Lucide::Terminal.into()),
                        name,
                        window,
                        cx,
                        move |mut sub, _, _| {
                            for entry in &entries {
                                let (entry, targets) = (entry.clone(), targets.clone());
                                let label = entry.label.clone();
                                sub = sub.item(
                                    PopupMenuItem::new(label).icon(Lucide::Terminal).on_click(
                                        move |_, window, cx| {
                                            let (entry, targets) = (entry.clone(), targets.clone());
                                            window.defer(cx, move |window, cx| {
                                                crate::custom_actions_ui::run_entry(
                                                    &entry, targets, window, cx,
                                                );
                                            });
                                        },
                                    ),
                                );
                            }
                            sub
                        },
                    )
                });
            }
        }
    }
}

/// "Open in <editor>" with the editor of the settings.
fn editor_row(rows: &mut Rows, g: &General, targets: Vec<PathBuf>) {
    if g.editor.trim().is_empty() || targets.is_empty() {
        return;
    }
    let (command, label) = (g.editor.clone(), trf("Открыть в {}", &[&crate::devtools::name_of(&g.editor)]));
    rows.put("editor", move |m, _, _| {
        let (command, targets) = (command.clone(), targets.clone());
        m.item(PopupMenuItem::new(label.clone()).icon(Lucide::Code).on_click(move |_, window, cx| {
            if let Err(e) = crate::devtools::open_editor(&command, &targets) {
                gpui_kit::component::WindowExt::push_notification(window, crate::i18n::say(&e), cx);
            }
        }))
    });
}

fn background_menu(
    menu: PopupMenu,
    spec: &Spec,
    g: &General,
    pane: &WeakEntity<FilePane>,
    focus: FocusHandle,
    filter: &str,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    ctx: &CommandCtx,
) -> PopupMenu {
    let menu = if filter.is_empty() {
        menu.item(action_strip(
            vec![
                strip(Lucide::ClipboardPaste, "Вставить", Box::new(PasteFiles), enabled("PasteFiles", ctx)),
                strip(Lucide::Undo2, "Отменить", Box::new(Undo), enabled("Undo", ctx)),
                strip(Lucide::Redo2, "Повторить", Box::new(Redo), enabled("Redo", ctx)),
                strip(Lucide::RefreshCw, "Обновить", Box::new(Refresh), enabled("Refresh", ctx)),
            ],
            focus,
        ))
    } else {
        menu
    };
    let mut rows = Rows::default();
    if enabled("NewFolder", ctx) {
        rows.pane("new-folder", tr("Новая папка"), Lucide::FolderPlus, &pane, |p, w, cx| {
            p.on_new_folder(&NewFolder, w, cx);
        });
    }
    if spec.new_files && enabled("NewFolder", ctx) {
        let (templates, pane) = (spec.templates.clone(), pane.clone());
        rows.put("new-file", move |menu, window, cx| {
            let (templates, pane) = (templates.clone(), pane.clone());
            menu.submenu_with_icon(Some(Lucide::FilePlus.into()), tr("Новый файл"), window, cx, move |mut sub, _, _| {
                for (i, (label, name, _)) in crate::new_file::BUILTIN.iter().enumerate() {
                    let kind = crate::new_file::Kind::Builtin(i);
                    let icon =
                        if name.ends_with(".txt") || name.ends_with(".md") { Lucide::FileText } else { Lucide::File };
                    sub = sub.item(pane_item(tr(label), icon, &pane, move |p, w, cx| p.new_file(kind.clone(), w, cx)));
                }
                if !templates.is_empty() {
                    sub = sub.separator();
                    for t in &templates {
                        let kind = crate::new_file::Kind::Template(t.clone());
                        let label = crate::new_file::template_label(t);
                        sub = sub.item(pane_item(label, Lucide::File, &pane, move |p, w, cx| {
                            p.new_file(kind.clone(), w, cx)
                        }));
                    }
                }
                sub
            })
        });
    }
    rows.group();
    if enabled("OpenTerminal", ctx) {
        rows.action("terminal", "Терминал здесь", Lucide::SquareTerminal, OpenTerminal);
    }
    editor_row(&mut rows, g, spec.here.clone().into_iter().collect());
    if enabled("OpenDiskUsage", ctx) {
        rows.action("disk-usage", "Анализ диска", Lucide::ChartPie, OpenDiskUsage);
    }
    if enabled("FindDuplicates", ctx) {
        rows.action("dupes", "Найти дубликаты…", Lucide::CopyPlus, FindDuplicates);
    }
    if spec.here.is_some() {
        plugin_rows(&mut rows, g, folderfox_plugin::Place::Background, &spec.here, &[]);
    }
    rows.group();
    if enabled("ToggleHidden", ctx) {
        let show_hidden = spec.show_hidden;
        rows.put("hidden-files", move |m, _, _| {
            m.menu_with_check(tr("Скрытые файлы"), show_hidden, Box::new(ToggleHidden))
        });
    }
    if enabled("ShowProperties", ctx) {
        rows.action("properties", "Свойства", Lucide::Info, ShowProperties);
    }
    system_row(&mut rows, pane, true);
    rows.show(menu, g, filter, window, cx)
}

/// Files Windows can start with administrator rights.
fn runnable(p: &std::path::Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "exe" | "msi" | "bat" | "cmd" | "lnk"))
}

/// A shortcut (.lnk on Windows) or a symbolic link.
pub fn is_link(p: &std::path::Path) -> bool {
    (cfg!(windows) && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")))
        || std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

#[cfg(any(windows, test))]
fn is_disk_image(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|ext| {
        ["iso", "vhd", "vhdx"].iter().any(|kind| ext.eq_ignore_ascii_case(kind))
    })
}

fn selection_menu(
    menu: PopupMenu,
    spec: &Spec,
    g: &General,
    pane: &WeakEntity<FilePane>,
    focus: FocusHandle,
    filter: &str,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    ctx: &CommandCtx,
) -> PopupMenu {
    let files = spec.selection.clone();
    let single = files.len() == 1;
    let any_dir = spec.selection_dirs > 0;

    // Everyday commands.
    let menu = if filter.is_empty() {
        menu.item(action_strip(
            vec![
                strip(Lucide::Scissors, "Вырезать", Box::new(CutFiles), enabled("CutFiles", ctx)),
                strip(Lucide::Copy, "Копировать", Box::new(CopyFiles), enabled("CopyFiles", ctx)),
                strip(Lucide::ClipboardPaste, "Вставить", Box::new(PasteFiles), enabled("PasteFiles", ctx)),
                strip(Lucide::PencilLine, "Переименовать", Box::new(Rename), enabled("Rename", ctx)),
                strip(Lucide::Trash, "В корзину", Box::new(DeleteToTrash), enabled("DeleteToTrash", ctx)),
            ],
            focus,
        ))
    } else {
        menu
    };
    let mut rows = Rows::default();

    // Open.
    if enabled("Open", ctx) {
        rows.action("open", "Открыть", Lucide::FolderOpen, Open);
    }
    if any_dir && enabled("OpenInNewTab", ctx) {
        rows.action("new-tab", "Открыть в новой вкладке", Lucide::FolderPlus, crate::workspace::OpenInNewTab);
    }
    if any_dir && enabled("OpenInOtherPane", ctx) {
        rows.action("other-pane", "Открыть в другой панели", Lucide::Columns2, crate::workspace::OpenInOtherPane);
    }
    if any_dir && enabled("OpenInNewWindow", ctx) {
        rows.action("new-window", "Открыть в новом окне", Lucide::AppWindow, OpenInNewWindow);
    }
    if enabled("QuickLook", ctx) {
        rows.action("quick-look", "Быстрый просмотр", Lucide::Eye, QuickLook);
    }
    open_with_row(&mut rows, spec, pane);
    if spec.pack {
        editor_row(&mut rows, g, files.clone());
    }
    #[cfg(target_os = "macos")]
    if single && spec.pack && matches!(crate::location::Location::parse(&files[0]), crate::location::Location::Local(_)) {
        let file = files[0].clone();
        rows.pane("reveal-finder", tr("Показать в Finder"), Lucide::FolderOpen, pane, move |_, window, cx| {
            let path = file.clone();
            cx.spawn_in(window, async move |_, cx| {
                if let Err(e) = cx.background_spawn(async move { crate::macos::open(&["-R"], &[path]) }).await {
                    let message = trf("Ошибка: {}", &[&e]);
                    let _ = cx.update(|window, cx| gpui_kit::component::WindowExt::push_notification(window, message, cx));
                }
            }).detach();
        });
    }
    #[cfg(windows)]
    if single && spec.pack && files[0].to_str().is_some_and(crate::change_owner::eligible_name) {
        let path = files[0].clone();
        rows.pane("change-owner", tr("Сменить владельца…"), Lucide::Shield, pane, move |_, window, cx| {
            crate::pane::confirm_change_owner(path.clone(), window, cx);
        });
    }
    #[cfg(windows)]
    if single && !any_dir && spec.pack && is_disk_image(&files[0]) {
        for (id, label, attach) in [
            ("mount-image", tr("Подключить образ только для чтения"), true),
            ("unmount-image", tr("Отключить образ"), false),
        ] {
            let file = files[0].clone();
            rows.pane(id, label, Lucide::HardDrive, pane, move |_, window, cx| {
                let path = file.clone();
                cx.spawn_in(window, async move |_, cx| {
                    let result = cx.background_spawn(async move {
                        folderfox_win::disk_image::set_attached(&path, attach)
                    }).await;
                    let message = match result {
                        Ok(()) if attach => tr("Образ подключён").to_string(),
                        Ok(()) => tr("Образ отключён").to_string(),
                        Err(e) => trf("Ошибка: {}", &[&e]),
                    };
                    let _ = cx.update(|window, cx| gpui_kit::component::WindowExt::push_notification(window, message, cx));
                }).detach();
            });
        }
    }
    if cfg!(windows) && single && runnable(&files[0]) {
        let file = files[0].clone();
        rows.pane("run-as", tr("Запуск от имени администратора"), Lucide::ShieldCheck, pane, move |p, w, cx| {
            p.shell_verb(file.clone(), "runas", w, cx)
        });
    }
    if single && (spec.in_search || spec.first_is_link) {
        let file = files[0].clone();
        rows.pane("location", tr("Расположение файла"), Lucide::FolderSearch, pane, move |p, w, cx| {
            p.open_location(file.clone(), w, cx)
        });
    }
    if spec.pack {
        custom_action_rows(&mut rows, &files, spec.selection_dirs);
    }

    if spec.git && single {
        rows.group();
        let file = files[0].clone();
        let log_file = file.clone();
        rows.pane("git-log", tr("История файла в Git"), Lucide::GitCommitHorizontal, pane, move |_, w, cx| {
            crate::git_ui::open_file(&log_file, false, w, cx)
        });
        if spec.selection_dirs == 0 && is_text_blame_candidate(&file) {
            rows.pane("git-blame", tr("Авторы строк"), Lucide::UserPen, pane, move |_, w, cx| {
                crate::git_ui::open_file(&file, true, w, cx)
            });
        }
    }

    // Path, links, archives, conversions.
    rows.group();
    if enabled("CopyPath", ctx) {
        rows.action("copy-path", "Копировать путь", Lucide::Clipboard, CopyPath);
    }
    if enabled("CopyNames", ctx) {
        rows.action("copy-names", "Копировать имена", Lucide::Clipboard, CopyNames);
    }
    if !spec.links.is_empty() {
        let (links, files, pane) = (spec.links.clone(), files.clone(), pane.clone());
        rows.put("link", move |menu, window, cx| {
            let (links, files, pane) = (links.clone(), files.clone(), pane.clone());
            menu.submenu_with_icon(Some(Lucide::Link.into()), tr("Создать ссылку"), window, cx, move |mut sub, _, _| {
                for kind in &links {
                    let (kind, files) = (*kind, files.clone());
                    sub = sub.item(pane_item(link_label(kind), Lucide::Link, &pane, move |p, w, cx| {
                        p.make_links(kind, files.clone(), w, cx)
                    }));
                }
                sub
            })
        });
    }
    if spec.archives {
        if enabled("ExtractHere", ctx) {
            rows.action("extract", "Распаковать сюда", Lucide::PackageOpen, ExtractHere);
        }
        if enabled("ExtractToFolder", ctx) {
            rows.action("extract", "Распаковать в папку", Lucide::FolderInput, ExtractToFolder);
        }
        if enabled("ExtractToOtherPane", ctx) {
            rows.action(
                "extract",
                "Распаковать в другую панель",
                Lucide::ArrowRight,
                crate::workspace::ExtractToOtherPane,
            );
        }
    }
    if (spec.pack || spec.archives) && enabled("CreateArchive", ctx) {
        rows.action("pack", "Создать архив…", Lucide::Package, CreateArchive);
    }
    if (spec.pack || spec.archives) && enabled("CompressToOtherPane", ctx) {
        rows.action(
            "pack",
            "Сжать в другую панель",
            Lucide::PackagePlus,
            crate::workspace::CompressToOtherPane,
        );
    }
    if enabled("CompareFiles", ctx) && files.len() == 2 && !any_dir {
        rows.action("compare-files", "Сравнить файлы", Lucide::Columns2, crate::workspace::CompareFiles);
    }
    if enabled("QuickConvert", ctx) {
        convert_row(&mut rows, g, &files, any_dir, pane);
    }
    if files.iter().any(|p| is_rotatable_image(p)) && enabled("RotateImageCw", ctx) {
        rows.put("rotate", |menu, window, cx| {
            menu.submenu_with_icon(Some(Lucide::RotateCw.into()), tr("Повернуть фото"), window, cx, |sub, _, _| {
                sub.menu_with_icon(tr("Повернуть фото на 90° вправо"), Lucide::RotateCw, Box::new(RotateImageCw))
                    .menu_with_icon(tr("Повернуть фото на 90° влево"), Lucide::RotateCcw, Box::new(RotateImageCcw))
            })
        });
    }

    // Organize and share.
    rows.group();
    if enabled("DuplicateFiles", ctx) {
        rows.action("duplicate", "Дублировать", Lucide::CopyPlus, DuplicateFiles);
    }
    if enabled("MoveToNewFolder", ctx) {
        rows.action("move-to-new-folder", "Новая папка из выделения…", Lucide::FolderInput, MoveToNewFolder);
    }
    if enabled("OpenTagPicker", ctx) {
        rows.action("tags", "Цветные теги…", Lucide::Tag, OpenTagPicker);
    }
    if enabled("AddToShelf", ctx) {
        rows.action("shelf", "Добавить на Полку", Lucide::Layers, AddToShelf);
    }
    if enabled("OpenLocalSend", ctx) {
        rows.action("localsend", "Отправить через LocalSend…", Lucide::Send, OpenLocalSend);
    }
    let pinnable = any_dir
        || files[0].extension().is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("lnk"));
    if cfg!(windows) && single && pinnable {
        let file = files[0].clone();
        rows.pane("pin-start", tr("Закрепить в меню «Пуск»"), Lucide::Pin, pane, move |p, w, cx| {
            p.shell_verb(file.clone(), "pintostartscreen", w, cx)
        });
    }
    if enabled("OpenDiskUsage", ctx) && any_dir {
        rows.action("disk-usage", "Анализ диска", Lucide::ChartPie, OpenDiskUsage);
    }

    // Only what a program can open: no archives' insides, no cloud.
    if spec.pack {
        if spec.selection_dirs == 0 {
            plugin_rows(&mut rows, g, folderfox_plugin::Place::Files, &spec.here, &files);
        } else if spec.selection_dirs == files.len() {
            plugin_rows(&mut rows, g, folderfox_plugin::Place::Folders, &spec.here, &files);
        }
    }

    rows.group();
    if enabled("ShowProperties", ctx) {
        rows.action("properties", "Свойства", Lucide::Info, ShowProperties);
    }
    system_row(&mut rows, pane, false);
    // Last and on its own, with a warning sign: unlike "To the bin" above,
    // this cannot be undone.
    if enabled("DeletePermanently", ctx) {
        rows.group();
        rows.action("delete", "Удалить навсегда…", Lucide::TriangleAlert, DeletePermanently);
    }
    let mut menu = rows.show(menu, g, filter, window, cx);
    if spec.cloud_sync && spec.pack && filter.is_empty() {
        menu = append_cloud_pin_items(menu, &spec.selection, pane.clone());
    }
    menu
}

/// "Open with": programs of the file type, editors, any other program.
fn open_with_row(rows: &mut Rows, spec: &Spec, pane: &WeakEntity<FilePane>) {
    let files = spec.selection.clone();
    let win_pick = cfg!(windows) && files.len() == 1 && spec.first_is_file;
    if spec.apps.is_empty() && spec.editors.is_empty() && spec.all_apps.is_empty() {
        if win_pick {
            let file = files[0].clone();
            rows.pane("open-with", tr("Открыть с помощью…"), Lucide::SquareArrowOutUpRight, pane, move |p, w, cx| {
                p.open_with_system(file.clone(), w, cx)
            });
        }
        return;
    }
    let (spec, pane) = (Rc::new(spec.clone()), pane.clone());
    rows.put("open-with", move |menu, window, cx| {
        let (spec, files, pane) = (spec.clone(), files.clone(), pane.clone());
        let icon = Some(Lucide::SquareArrowOutUpRight.into());
        menu.submenu_with_icon(icon, tr("Открыть с помощью"), window, cx, move |mut sub, window, cx| {
            let Spec { apps, editors, all_apps, app_icons, .. } = &*spec;
            for app in apps {
                let (app, files) = (app.clone(), files.clone());
                sub = sub.item(app_item(&app, app_icons).on_click({
                    let pane = pane.clone();
                    move |_, window, cx| {
                        let _ = pane.update(cx, |p, cx| p.open_with(app.clone(), files.clone(), window, cx));
                    }
                }));
            }
            if !apps.is_empty() && !editors.is_empty() {
                sub = sub.separator();
            }
            for (name, prog) in editors {
                let (prog, targets) = (prog.clone(), files.clone());
                sub = sub.item(PopupMenuItem::new(name.clone()).on_click(move |_, _, _| {
                    let mut cmd = std::process::Command::new(&prog);
                    let safe_targets: Vec<std::path::PathBuf> = targets
                        .iter()
                        .map(|p| {
                            if p.to_string_lossy().starts_with('-') {
                                std::path::Path::new(".").join(p)
                            } else {
                                p.clone()
                            }
                        })
                        .collect();
                    #[cfg(unix)]
                    if targets.iter().any(|p| p.to_string_lossy().starts_with('-')) {
                        cmd.arg("--");
                    }
                    if let Ok(mut child) = cmd.args(&safe_targets).spawn() {
                        std::thread::spawn(move || {
                            let _ = child.wait();
                        });
                    }
                }));
            }
            if !all_apps.is_empty() {
                let (spec, files, pane) = (spec.clone(), files.clone(), pane.clone());
                if !apps.is_empty() {
                    sub = sub.separator();
                }
                sub = sub.submenu(tr("Другая программа"), window, cx, move |mut list, _, _| {
                    list = list.scrollable(true).max_h(crate::ui::s(420.));
                    for app in &spec.all_apps {
                        let (app, files, pane) = (app.clone(), files.clone(), pane.clone());
                        list = list.item(PopupMenuItem::new(app.name.clone()).on_click(move |_, window, cx| {
                            let _ = pane.update(cx, |p, cx| p.open_with(app.clone(), files.clone(), window, cx));
                        }));
                    }
                    list
                });
            }
            if win_pick {
                let file = files[0].clone();
                sub = sub.separator().item(PopupMenuItem::new(tr("Выбрать программу…")).on_click({
                    let pane = pane.clone();
                    move |_, window, cx| {
                        let _ = pane.update(cx, |p, cx| p.open_with_system(file.clone(), window, cx));
                    }
                }));
            }
            // Linux: remember one of the applications as the system default
            // for the file's MIME type through xdg-mime (off the UI thread).
            #[cfg(target_os = "linux")]
            if !apps.is_empty() {
                let (spec_always, files_always) = (spec.clone(), files.clone());
                sub = sub.separator().submenu(tr("Всегда открывать в…"), window, cx, move |mut list, _, _| {
                    for app in &spec_always.apps {
                        let (app, files) = (app.clone(), files_always.clone());
                        list = list.item(app_item(&app, &spec_always.app_icons).on_click(move |_, window, cx| {
                            let Some(path) = files.first().cloned() else { return };
                            let id = app.id.clone();
                            window
                                .spawn(cx, async move |cx| {
                                    let res = cx
                                        .background_spawn(async move { crate::apps::set_default_app(&path, &id) })
                                        .await;
                                    let _ = cx.update(|window, cx| {
                                        let note = match res {
                                            Ok(()) => {
                                                gpui_kit::component::notification::Notification::success(tr(
                                                    "Приложение по умолчанию обновлено",
                                                ))
                                            }
                                            Err(e) => gpui_kit::component::notification::Notification::error(trf(
                                                "Не удалось изменить приложение по умолчанию: {}",
                                                &[&crate::i18n::say(&e)],
                                            )),
                                        };
                                        gpui_kit::component::WindowExt::push_notification(window, note, cx);
                                    });
                                })
                                .detach();
                        }));
                    }
                    list
                });
            }
            sub
        })
    });
}

/// True when `path` is a plausible line-oriented text file for `git blame`.
/// Excludes known binary formats (archives, images, audio/video, office docs, executables).
fn is_text_blame_candidate(path: &std::path::Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()) else {
        return true;
    };
    !matches!(
        ext.as_str(),
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" | "iso" | "cab" | "dmg"
            | "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff" | "avif"
            | "heic" | "heif" | "jxl" | "jp2" | "psd" | "raw" | "cr2" | "nef" | "arw" | "dng"
            | "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" | "wma"
            | "mp4" | "mkv" | "webm" | "mov" | "avi" | "wmv" | "flv"
            | "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp" | "epub"
            | "exe" | "dll" | "so" | "dylib" | "bin" | "o" | "a" | "lib" | "pdb" | "wasm" | "class" | "jar"
            | "ttf" | "otf" | "woff" | "woff2" | "sqlite" | "db" | "stl" | "glb" | "fbx" | "fig"
    )
}

/// "Convert to". Only plain local files: the result is written next to the
/// source, which archives, cloud and shell (MTP) locations cannot take.
fn convert_row(rows: &mut Rows, g: &General, files: &[PathBuf], any_dir: bool, pane: &WeakEntity<FilePane>) {
    let local = |p: &PathBuf| crate::location::Location::parse(p).is_on_disk();
    if any_dir || files.is_empty() || !files.iter().all(local) {
        return;
    }
    // PATH lookup only when some file is audio/video.
    let needs_ffmpeg = files.iter().any(|p| crate::convert::wants_ffmpeg(&crate::convert::ext_of(p)));
    let ffmpeg_found = crate::convert::ffmpeg_path(&g.convert).is_some();
    let all_need_ffmpeg =
        needs_ffmpeg && files.iter().all(|p| crate::convert::wants_ffmpeg(&crate::convert::ext_of(p)));
    let offers = crate::convert::offers(files, needs_ffmpeg && ffmpeg_found);
    let photos = files.iter().all(|p| crate::convert_craft::is_photo(&crate::convert::ext_of(p)));
    let missing_ffmpeg = all_need_ffmpeg && !ffmpeg_found;
    if offers.is_empty() && !photos && !missing_ffmpeg {
        return;
    }
    let (offers, files, pane) = (Rc::new(offers), files.to_vec(), pane.clone());
    rows.put("convert", move |menu, window, cx| {
        let (offers, files, pane) = (offers.clone(), files.clone(), pane.clone());
        let icon = Some(Lucide::ArrowRightLeft.into());
        menu.submenu_with_icon(icon, tr("Конвертировать в"), window, cx, move |mut sub, _, _| {
            if missing_ffmpeg {
                return sub.item(
                    PopupMenuItem::new(tr("Нужен ffmpeg — см. Настройки → Программы"))
                        .icon(Lucide::Settings)
                        .on_click(|_, window, cx| {
                            window.defer(cx, |window, cx| crate::settings::open_programs(window, cx));
                        }),
                );
            }
            for offer in offers.iter() {
                let label = if offer.lossy { trf("{} (с потерями)", &[&offer.label]) } else { offer.label.clone() };
                let (offer, files) = (offer.clone(), files.clone());
                sub = sub.item(PopupMenuItem::new(label).on_click({
                    let pane = pane.clone();
                    move |_, window, cx| {
                        let _ = pane.update(cx, |p, cx| p.convert_files(files.clone(), offer.clone(), window, cx));
                    }
                }));
            }
            // Every ffmpeg option in a dialog, for audio/video selections.
            if offers.iter().any(|o| matches!(o.engine, crate::convert::Engine::Ffmpeg(_))) {
                let files = files.clone();
                sub = sub.separator().item(pane_item(tr("Расширенные…").to_string(), Lucide::Settings2, &pane, move |_, w, cx| {
                    let (files, pane) = (files.clone(), cx.entity().downgrade());
                    w.defer(cx, move |w, cx| crate::convert_ui::open(files, pane, w, cx));
                }));
            }
            // The same for pictures; their own format too, for smaller copies.
            if photos {
                let files = files.clone();
                sub = sub.separator().item(pane_item(tr("Расширенные…").to_string(), Lucide::Settings2, &pane, move |_, w, cx| {
                    let (files, pane) = (files.clone(), cx.entity().downgrade());
                    w.defer(cx, move |w, cx| crate::convert_photo_ui::open(files, pane, w, cx));
                }));
            }
            sub
        })
    });
}

/// Pins ("always keep on device") or unpins ("free up space") cloud
/// placeholder files off the UI thread, then reloads the pane.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn run_cloud_pin(
    paths: Vec<PathBuf>,
    pin: bool,
    pane: WeakEntity<FilePane>,
    window: &mut Window,
    cx: &mut App,
) {
    #[cfg(not(windows))]
    {
        let _ = (paths, pin, pane, window, cx);
    }
    #[cfg(windows)]
    {
        window
            .spawn(cx, async move |cx| {
                let (succeeded, first_error) = cx
                    .background_spawn(async move {
                        use folderfox_win::syncroots::{PinState, set_pin_state};
                        let state = if pin { PinState::Pinned } else { PinState::Unpinned };
                        let mut succeeded = 0usize;
                        let mut first_error = None;
                        for path in &paths {
                            match set_pin_state(path, state, true) {
                                Ok(()) => succeeded += 1,
                                Err(e) => {
                                    if first_error.is_none() {
                                        first_error = Some(e);
                                    }
                                }
                            }
                        }
                        (succeeded, first_error)
                    })
                    .await;
                let _ = cx.update(|window, cx| {
                    if let Some(e) = first_error {
                        let note = gpui_kit::component::notification::Notification::error(trf(
                            "Не удалось изменить облачное состояние: {}",
                            &[&crate::i18n::say(&e)],
                        ));
                        gpui_kit::component::WindowExt::push_notification(window, note, cx);
                    }
                    if succeeded > 0 {
                        let text = if pin {
                            trf("Закреплено на устройстве: {}", &[&succeeded])
                        } else {
                            trf("Запрошено освобождение места: {}", &[&succeeded])
                        };
                        let note = gpui_kit::component::notification::Notification::success(text);
                        gpui_kit::component::WindowExt::push_notification(window, note, cx);
                    }
                    let _ = pane.update(cx, |p, cx| p.reload(cx));
                });
            })
            .detach();
    }
}

/// Appends the cloud pin/unpin items to a context menu (Windows only).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn append_cloud_pin_items(
    menu: PopupMenu,
    paths: &[PathBuf],
    pane: WeakEntity<FilePane>,
) -> PopupMenu {
    #[cfg(not(windows))]
    {
        let _ = (paths, pane);
        menu
    }
    #[cfg(windows)]
    {
        if paths.is_empty() {
            return menu;
        }
        let pin_paths = paths.to_vec();
        let pin_pane = pane.clone();
        let free_paths = paths.to_vec();
        let free_pane = pane;
        menu.item(
            PopupMenuItem::new(tr("Всегда хранить на устройстве"))
                .icon(Lucide::HardDrive)
                .on_click(move |_, window, cx| {
                    run_cloud_pin(pin_paths.clone(), true, pin_pane.clone(), window, cx);
                }),
        )
        .item(
            PopupMenuItem::new(tr("Освободить место"))
                .icon(Lucide::Cloud)
                .on_click(move |_, window, cx| {
                    run_cloud_pin(free_paths.clone(), false, free_pane.clone(), window, cx);
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Lucide, PopupMenu, action_strip, strip};
    use crate::pane::{CopyFiles, DeleteToTrash, Rename};
    use core::prelude::v1::test;
    use gpui_kit::{
        Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, Modifiers,
        ParentElement as _, Render, Styled as _, TestAppContext, Window, div,
    };

    struct Host {
        focus: FocusHandle,
        menu: Entity<PopupMenu>,
        ran: Vec<&'static str>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .track_focus(&self.focus)
                .on_action(cx.listener(|this, _: &CopyFiles, _, _| this.ran.push("copy")))
                .on_action(cx.listener(|this, _: &Rename, _, _| this.ran.push("rename")))
                .on_action(cx.listener(|this, _: &DeleteToTrash, _, _| this.ran.push("delete")))
                .child(self.menu.clone())
        }
    }

    #[test]
    fn disk_image_extensions_are_exact() {
        for name in ["disc.ISO", "data.vhd", "data.VhDx"] {
            assert!(super::is_disk_image(std::path::Path::new(name)));
        }
        for name in ["disc.iso.exe", "data.img", "data.vhdx.zip"] {
            assert!(!super::is_disk_image(std::path::Path::new(name)));
        }
    }

    #[test]
    fn rows_go_where_the_settings_say() {
        use super::{Place, ROWS, default_place, place, set_place};
        let mut g = crate::settings::General::default();
        for (id, ..) in ROWS {
            let def = default_place(id);
            assert_eq!(place(&g, id), def, "{id}");
            for to in [Place::More, Place::Hidden, Place::Menu, def] {
                set_place(&mut g, id, to);
                assert_eq!(place(&g, id), to, "{id}");
            }
        }
        assert!(g.menu_rows.is_empty());
        // Switched off before rows could be moved.
        g.ui.feat_convert = false;
        assert_eq!(place(&g, "convert"), Place::Hidden);
        // Not in the list: always there.
        assert_eq!(place(&g, "delete"), Place::Menu);
    }

    /// The strip of 0.1.1 forgot the pressed button before the click ran.
    #[gpui_kit::test]
    fn strip_buttons_run_their_action(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (host, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            let item = action_strip(
                vec![
                    strip(Lucide::Copy, "Копир.", Box::new(CopyFiles), true),
                    strip(Lucide::PencilLine, "Переим.", Box::new(Rename), false),
                    strip(Lucide::Trash, "Удалить", Box::new(DeleteToTrash), true),
                ],
                focus.clone(),
            );
            let menu = PopupMenu::build(window, cx, |menu, _, _| menu.min_w(crate::ui::s(320.)).item(item));
            Host { focus, menu, ran: Vec::new() }
        });
        for button in ["menu-strip-0", "menu-strip-1", "menu-strip-2"] {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let at = cx.debug_bounds(button).expect("button is drawn").center();
            cx.simulate_click(at, Modifiers::default());
            cx.run_until_parked();
        }
        // The disabled one does nothing.
        host.read_with(cx, |h, _| assert_eq!(h.ran, ["copy", "delete"]));
    }

    #[test]
    fn custom_actions_group_into_submenus_preserving_order() {
        use super::{CustomActionGroup, group_custom_actions};
        use crate::custom_actions_ui::ActionEntry;
        use folderfox_core::custom_actions::ActionScope;

        let make = |id: &str, submenu: Option<&str>| ActionEntry {
            id: id.into(),
            label: id.into(),
            command: "echo {path}".into(),
            extensions: String::new(),
            scope: ActionScope::Any,
            enabled: true,
            confirm_before_run: false,
            submenu: submenu.map(str::to_string),
        };

        let grouped = group_custom_actions(vec![
            make("flat-1", None),
            make("git-status", Some("Git")),
            make("flat-ws", Some("   ")),
            make("img-opt", Some("Images")),
            make("git-diff", Some(" Git ")),
            make("flat-2", Some("")),
        ]);

        assert_eq!(grouped.len(), 5);
        assert!(matches!(&grouped[0], CustomActionGroup::Flat(e) if e.id == "flat-1"));
        assert!(matches!(
            &grouped[1],
            CustomActionGroup::Submenu { name, entries }
                if name == "Git" && entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>() == ["git-status", "git-diff"]
        ));
        assert!(matches!(&grouped[2], CustomActionGroup::Flat(e) if e.id == "flat-ws"));
        assert!(matches!(
            &grouped[3],
            CustomActionGroup::Submenu { name, entries }
                if name == "Images" && entries.len() == 1 && entries[0].id == "img-opt"
        ));
        assert!(matches!(&grouped[4], CustomActionGroup::Flat(e) if e.id == "flat-2"));
    }
}
