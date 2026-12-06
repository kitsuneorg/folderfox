//! Own context menu of a file pane, drawn inside the main window, laid out
//! like the Windows 11 one: a strip of the everyday commands (cut, copy,
//! paste, rename, delete) as icons on top, then short groups with an icon on
//! every row: open, path and conversions, organize and share, properties.
//! Items bound to pane actions show their key hints and dispatch through the
//! pane's focus handle; the rest call the pane directly. Only rows that apply
//! to the selection are shown.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::apps::DesktopApp;
use crate::i18n::{tr, trf};
use crate::ops::LinkKind;
use crate::pane::{
    AddToShelf, CopyFiles, CopyPath, OpenInNewWindow, CreateArchive, CutFiles, DeletePermanently, DeleteToTrash, ExtractHere,
    ExtractToFolder, FilePane, NewFolder, Open, OpenTagPicker, PasteFiles, QuickLook, Refresh,
    Rename, RotateImageCcw, RotateImageCw, ShowProperties, ToggleHidden,
};
use crate::workspace::{FindDuplicates, OpenDiskUsage, OpenLocalSend, OpenTerminal, Redo, Undo};

/// What the menu is for; computed off the UI thread (MIME lookup, link probing).
#[derive(Clone, Default)]
pub struct Spec {
    /// Selected items; empty = the folder background.
    pub selection: Vec<PathBuf>,
    /// Applications for "Open with" (empty = no submenu).
    pub apps: Vec<DesktopApp>,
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
                    .flex_1()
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
        // Mouse down outside a button: nothing to run.
        let reset = pick.clone();
        div().w_full().on_mouse_down(MouseButton::Left, move |_, _, _| reset.set(None)).child(row)
    })
    .on_click(move |_, window, cx| {
        if let Some(i) = chosen.take() {
            focus.focus(window, cx);
            window.dispatch_action(actions[i].boxed_clone(), cx);
        }
    })
}

/// Builds the popup for `spec`. `focus` is the pane's focus handle (target of
/// the actions), `pane` receives the non-action commands.
pub fn build(
    spec: Spec,
    pane: WeakEntity<FilePane>,
    focus: FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<PopupMenu> {
    let ui = crate::settings::General::get(cx).ui;
    PopupMenu::build(window, cx, move |menu, window, cx| {
        let menu = menu.action_context(focus.clone()).min_w(crate::ui::s(320.));
        if spec.selection.is_empty() {
            background_menu(menu, &spec, &ui, &pane, focus.clone(), window, cx)
        } else {
            selection_menu(menu, &spec, &ui, &pane, focus.clone(), window, cx)
        }
    })
}

/// "Show more options": the menu of Windows itself, last as in Explorer.
fn system_menu_item(menu: PopupMenu, pane: &WeakEntity<FilePane>, background: bool) -> PopupMenu {
    if !cfg!(windows) {
        return menu;
    }
    menu.separator().item(pane_item(tr("Показать дополнительные параметры"), Lucide::Ellipsis, pane, move |p, w, cx| {
        p.show_system_menu(background, w, cx)
    }))
}

fn background_menu(
    mut menu: PopupMenu,
    spec: &Spec,
    ui: &crate::settings::UiConfig,
    pane: &WeakEntity<FilePane>,
    focus: FocusHandle,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    menu = menu
        .item(action_strip(
            vec![
                strip(Lucide::ClipboardPaste, "Вставить", Box::new(PasteFiles), true),
                strip(Lucide::Undo2, "Отменить", Box::new(Undo), true),
                strip(Lucide::Redo2, "Повторить", Box::new(Redo), true),
                strip(Lucide::RefreshCw, "Обновить", Box::new(Refresh), true),
            ],
            focus,
        ))
        .separator()
        .menu_with_icon(tr("Новая папка"), Lucide::FolderPlus, Box::new(NewFolder));
    if ui.feat_new_file && spec.new_files {
        let (templates, pane) = (spec.templates.clone(), pane.clone());
        menu = menu.submenu_with_icon(Some(Lucide::FilePlus.into()), tr("Новый файл"), window, cx, move |mut sub, _, _| {
            for (i, (label, name, _)) in crate::new_file::BUILTIN.iter().enumerate() {
                let kind = crate::new_file::Kind::Builtin(i);
                let icon = if name.ends_with(".txt") || name.ends_with(".md") { Lucide::FileText } else { Lucide::File };
                sub = sub.item(pane_item(tr(label), icon, &pane, move |p, w, cx| p.new_file(kind.clone(), w, cx)));
            }
            if !templates.is_empty() {
                sub = sub.separator();
                for t in &templates {
                    let kind = crate::new_file::Kind::Template(t.clone());
                    sub = sub.item(pane_item(crate::new_file::template_label(t), Lucide::File, &pane, move |p, w, cx| {
                        p.new_file(kind.clone(), w, cx)
                    }));
                }
            }
            sub
        });
    }
    if ui.feat_terminal || ui.feat_disk_usage || ui.feat_dupes {
        menu = menu.separator();
    }
    if ui.feat_terminal {
        menu = menu.menu_with_icon(tr("Терминал здесь"), Lucide::SquareTerminal, Box::new(OpenTerminal));
    }
    if ui.feat_disk_usage {
        menu = menu.menu_with_icon(tr("Анализ диска (Treemap)…"), Lucide::ChartPie, Box::new(OpenDiskUsage));
    }
    if ui.feat_dupes {
        menu = menu.menu_with_icon(tr("Найти дубликаты…"), Lucide::CopyPlus, Box::new(FindDuplicates));
    }
    menu = menu
        .separator()
        .menu_with_check(tr("Скрытые файлы"), spec.show_hidden, Box::new(ToggleHidden))
        .menu_with_icon(tr("Свойства"), Lucide::Info, Box::new(ShowProperties));
    system_menu_item(menu, pane, true)
}

/// Files Windows can start with administrator rights.
fn runnable(p: &std::path::Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "exe" | "msi" | "bat" | "cmd" | "lnk"))
}

/// A shortcut (.lnk on Windows) or a symbolic link.
fn is_link(p: &std::path::Path) -> bool {
    (cfg!(windows) && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")))
        || std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

fn selection_menu(
    mut menu: PopupMenu,
    spec: &Spec,
    ui: &crate::settings::UiConfig,
    pane: &WeakEntity<FilePane>,
    focus: FocusHandle,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let files = spec.selection.clone();
    let single = files.len() == 1;
    let any_dir = files.iter().any(|p| p.is_dir());

    // Everyday commands.
    menu = menu
        .item(action_strip(
            vec![
                strip(Lucide::Scissors, "Вырезать", Box::new(CutFiles), true),
                strip(Lucide::Copy, "Копир.", Box::new(CopyFiles), true),
                strip(Lucide::ClipboardPaste, "Вставить", Box::new(PasteFiles), true),
                strip(Lucide::PencilLine, "Переим.", Box::new(Rename), single),
                strip(Lucide::Trash, "Удалить", Box::new(DeleteToTrash), true),
            ],
            focus,
        ))
        .separator();

    // Open.
    menu = menu.menu_with_icon(tr("Открыть"), Lucide::FolderOpen, Box::new(Open));
    if any_dir {
        menu = menu.menu_with_icon(tr("Открыть в новом окне"), Lucide::AppWindow, Box::new(OpenInNewWindow));
    }
    if ui.feat_quicklook {
        menu = menu.menu_with_icon(tr("Быстрый просмотр"), Lucide::Eye, Box::new(QuickLook));
    }
    let win_pick = cfg!(windows) && single && files[0].is_file();
    if !spec.apps.is_empty() || !spec.editors.is_empty() {
        let (apps, editors) = (spec.apps.clone(), spec.editors.clone());
        let (files, pane) = (files.clone(), pane.clone());
        let icon = Some(Lucide::SquareArrowOutUpRight.into());
        menu = menu.submenu_with_icon(icon, tr("Открыть с помощью"), window, cx, move |mut sub, _, _| {
            for app in &apps {
                let (app, files) = (app.clone(), files.clone());
                sub = sub.item(PopupMenuItem::new(app.name.clone()).on_click({
                    let pane = pane.clone();
                    move |_, window, cx| {
                        let _ = pane.update(cx, |p, cx| p.open_with(app.clone(), files.clone(), window, cx));
                    }
                }));
            }
            if !apps.is_empty() && !editors.is_empty() {
                sub = sub.separator();
            }
            for (name, prog) in &editors {
                let (prog, targets) = (prog.clone(), files.clone());
                sub = sub.item(PopupMenuItem::new(name.clone()).on_click(move |_, _, _| {
                    if let Ok(mut child) = std::process::Command::new(&prog).args(&targets).spawn() {
                        std::thread::spawn(move || {
                            let _ = child.wait();
                        });
                    }
                }));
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
            sub
        });
    } else if win_pick {
        let file = files[0].clone();
        menu = menu.item(pane_item(tr("Открыть с помощью…"), Lucide::SquareArrowOutUpRight, pane, move |p, w, cx| {
            p.open_with_system(file.clone(), w, cx)
        }));
    }
    if cfg!(windows) && ui.feat_run_as_admin && single && runnable(&files[0]) {
        let file = files[0].clone();
        menu = menu.item(pane_item(tr("Запуск от имени администратора"), Lucide::ShieldCheck, pane, move |p, w, cx| {
            p.shell_verb(file.clone(), "runas", w, cx)
        }));
    }
    if ui.feat_open_location && single && (spec.in_search || is_link(&files[0])) {
        let file = files[0].clone();
        menu = menu.item(pane_item(tr("Расположение файла"), Lucide::FolderSearch, pane, move |p, w, cx| {
            p.open_location(file.clone(), w, cx)
        }));
    }

    // Path, links, archives, conversions.
    menu = menu.separator().menu_with_icon(tr("Копировать путь"), Lucide::Clipboard, Box::new(CopyPath));
    if !spec.links.is_empty() {
        let (links, files, pane) = (spec.links.clone(), files.clone(), pane.clone());
        menu = menu.submenu_with_icon(Some(Lucide::Link.into()), tr("Создать ссылку"), window, cx, move |mut sub, _, _| {
            for kind in &links {
                let (kind, files) = (*kind, files.clone());
                sub = sub.item(pane_item(link_label(kind), Lucide::Link, &pane, move |p, w, cx| {
                    p.make_links(kind, files.clone(), w, cx)
                }));
            }
            sub
        });
    }
    if spec.archives {
        menu = menu
            .menu_with_icon(tr("Распаковать сюда"), Lucide::PackageOpen, Box::new(ExtractHere))
            .menu_with_icon(tr("Распаковать в папку"), Lucide::FolderInput, Box::new(ExtractToFolder));
    }
    if spec.pack || spec.archives {
        menu = menu.menu_with_icon(tr("Создать архив…"), Lucide::Package, Box::new(CreateArchive));
    }
    // Only plain local files: the result is written next to the source, which
    // archives, cloud and shell (MTP) locations cannot take.
    let convertible = ui.feat_convert
        && !any_dir
        && !files.is_empty()
        && files.iter().all(|p| {
            !crate::fs::archive::is_inside(p) && !crate::cloud_vfs::is_cloud(p) && !crate::fs::is_shell_path(p)
        });
    if convertible {
        let cfg = crate::settings::General::get(cx).convert;
        // PATH lookup only when some file is audio/video.
        let needs_ffmpeg = files.iter().any(|p| crate::convert::wants_ffmpeg(&crate::convert::ext_of(p)));
        let offers = crate::convert::offers(&files, needs_ffmpeg && crate::convert::ffmpeg_path(&cfg).is_some());
        if !offers.is_empty() {
            let (files, pane) = (files.clone(), pane.clone());
            let icon = Some(Lucide::ArrowRightLeft.into());
            menu = menu.submenu_with_icon(icon, tr("Конвертировать в"), window, cx, move |mut sub, _, _| {
                for offer in &offers {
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
                sub
            });
        }
    }
    if files.iter().any(|p| is_rotatable_image(p)) {
        menu = menu.submenu_with_icon(Some(Lucide::RotateCw.into()), tr("Повернуть фото"), window, cx, |sub, _, _| {
            sub.menu_with_icon(tr("Повернуть фото на 90° вправо"), Lucide::RotateCw, Box::new(RotateImageCw))
                .menu_with_icon(tr("Повернуть фото на 90° влево"), Lucide::RotateCcw, Box::new(RotateImageCcw))
        });
    }

    // Organize and share.
    let pin = cfg!(windows)
        && ui.feat_pin_start
        && single
        && (files[0].is_dir()
            || files[0].extension().is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("lnk")));
    let disk_usage = ui.feat_disk_usage && any_dir;
    if ui.feat_tags || ui.feat_shelf || ui.feat_localsend || pin || disk_usage {
        menu = menu.separator();
    }
    if ui.feat_tags {
        menu = menu.menu_with_icon(tr("Цветные теги…"), Lucide::Tag, Box::new(OpenTagPicker));
    }
    if ui.feat_shelf {
        menu = menu.menu_with_icon(tr("Добавить на Полку"), Lucide::Layers, Box::new(AddToShelf));
    }
    if ui.feat_localsend {
        menu = menu.menu_with_icon(tr("Отправить через LocalSend…"), Lucide::Send, Box::new(OpenLocalSend));
    }
    if pin {
        let file = files[0].clone();
        menu = menu.item(pane_item(tr("Закрепить в меню «Пуск»"), Lucide::Pin, pane, move |p, w, cx| {
            p.shell_verb(file.clone(), "pintostartscreen", w, cx)
        }));
    }
    if disk_usage {
        menu = menu.menu_with_icon(tr("Анализ диска (Treemap)…"), Lucide::ChartPie, Box::new(OpenDiskUsage));
    }

    menu = menu
        .separator()
        .menu_with_icon(tr("Удалить навсегда"), Lucide::Trash, Box::new(DeletePermanently))
        .menu_with_icon(tr("Свойства"), Lucide::Info, Box::new(ShowProperties));
    system_menu_item(menu, pane, false)
}
