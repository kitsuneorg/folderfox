//! Own context menu of a file pane: a plain list in the style of 0.11 (label +
//! key hint), drawn inside the main window. Items bound to pane actions show
//! their key hints and dispatch through the pane's focus handle; the rest call
//! the pane directly. Only rows that apply to the selection are shown.

use std::path::PathBuf;

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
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
    pane: &WeakEntity<FilePane>,
    f: impl Fn(&mut FilePane, &mut Window, &mut Context<FilePane>) + 'static,
) -> PopupMenuItem {
    let pane = pane.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let _ = pane.update(cx, |p, cx| f(p, window, cx));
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
        let menu = menu.action_context(focus).min_w(crate::ui::s(230.));
        if spec.selection.is_empty() {
            background_menu(menu, &spec, &ui, &pane)
        } else {
            selection_menu(menu, &spec, &ui, &pane, window, cx)
        }
    })
}

fn background_menu(
    mut menu: PopupMenu,
    spec: &Spec,
    ui: &crate::settings::UiConfig,
    pane: &WeakEntity<FilePane>,
) -> PopupMenu {
    menu = menu
        .menu(tr("Вставить"), Box::new(PasteFiles))
        .menu(tr("Отменить"), Box::new(Undo))
        .menu(tr("Повторить"), Box::new(Redo))
        .separator()
        .menu(tr("Новая папка"), Box::new(NewFolder));
    if ui.feat_dupes {
        menu = menu.menu(tr("Найти дубликаты…"), Box::new(FindDuplicates));
    }
    if ui.feat_disk_usage {
        menu = menu.menu(tr("Анализ диска (Treemap)…"), Box::new(OpenDiskUsage));
    }
    if ui.feat_terminal {
        menu = menu.menu(tr("Терминал здесь"), Box::new(OpenTerminal));
    }
    menu = menu
        .separator()
        .menu_with_check(tr("Скрытые файлы"), spec.show_hidden, Box::new(ToggleHidden))
        .menu(tr("Обновить"), Box::new(Refresh))
        .separator()
        .menu(tr("Свойства"), Box::new(ShowProperties));
    if cfg!(windows) {
        menu = menu
            .separator()
            .item(pane_item(tr("Системное меню Windows…"), pane, |p, w, cx| p.show_system_menu(true, w, cx)));
    }
    menu
}

fn selection_menu(
    mut menu: PopupMenu,
    spec: &Spec,
    ui: &crate::settings::UiConfig,
    pane: &WeakEntity<FilePane>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let files = spec.selection.clone();
    let single = files.len() == 1;
    menu = menu.menu(tr("Открыть"), Box::new(Open));
    let any_dir = files.iter().any(|p| p.is_dir());
    if any_dir {
        menu = menu.menu(tr("Открыть в новом окне"), Box::new(OpenInNewWindow));
    }
    if ui.feat_quicklook {
        menu = menu.menu(tr("Быстрый просмотр"), Box::new(QuickLook));
    }
    let win_pick = cfg!(windows) && single && files[0].is_file();
    if !spec.apps.is_empty() || !spec.editors.is_empty() {
        let (apps, editors) = (spec.apps.clone(), spec.editors.clone());
        let (files, pane) = (files.clone(), pane.clone());
        menu = menu.submenu(tr("Открыть с помощью"), window, cx, move |mut sub, _, _| {
            for app in &apps {
                let (app, files) = (app.clone(), files.clone());
                sub = sub.item(pane_item(app.name.clone(), &pane, move |p, w, cx| {
                    p.open_with(app.clone(), files.clone(), w, cx)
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
                sub = sub.separator().item(pane_item(tr("Выбрать программу…"), &pane, move |p, w, cx| {
                    p.open_with_system(file.clone(), w, cx)
                }));
            }
            sub
        });
    } else if win_pick {
        let file = files[0].clone();
        menu = menu.item(pane_item(tr("Открыть с помощью…"), pane, move |p, w, cx| {
            p.open_with_system(file.clone(), w, cx)
        }));
    }
    menu = menu
        .separator()
        .menu(tr("Вырезать"), Box::new(CutFiles))
        .menu(tr("Копировать"), Box::new(CopyFiles))
        .menu(tr("Вставить"), Box::new(PasteFiles));
    menu = menu.menu(tr("Копировать путь"), Box::new(CopyPath));
    menu = menu
        .separator()
        .menu_with_enable(tr("Переименовать"), Box::new(Rename), single)
        .menu(tr("Удалить в корзину"), Box::new(DeleteToTrash))
        .menu(tr("Удалить навсегда"), Box::new(DeletePermanently));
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
            menu = menu.separator().submenu(tr("Конвертировать в"), window, cx, move |mut sub, _, _| {
                for offer in &offers {
                    let label = if offer.lossy { trf("{} (с потерями)", &[&offer.label]) } else { offer.label.clone() };
                    let (offer, files) = (offer.clone(), files.clone());
                    sub = sub.item(pane_item(label, &pane, move |p, w, cx| p.convert_files(files.clone(), offer.clone(), w, cx)));
                }
                // Every ffmpeg option in a dialog, for audio/video selections.
                if offers.iter().any(|o| matches!(o.engine, crate::convert::Engine::Ffmpeg(_))) {
                    let files = files.clone();
                    sub = sub.separator().item(pane_item(tr("Расширенные…").to_string(), &pane, move |_, w, cx| {
                        let (files, pane) = (files.clone(), cx.entity().downgrade());
                        w.defer(cx, move |w, cx| crate::convert_ui::open(files, pane, w, cx));
                    }));
                }
                sub
            });
        }
    }
    if !spec.links.is_empty() || spec.archives || spec.pack {
        menu = menu.separator();
    }
    if !spec.links.is_empty() {
        let (links, files, pane) = (spec.links.clone(), files.clone(), pane.clone());
        menu = menu.submenu(tr("Создать ссылку"), window, cx, move |mut sub, _, _| {
            for kind in &links {
                let (kind, files) = (*kind, files.clone());
                sub = sub.item(pane_item(link_label(kind), &pane, move |p, w, cx| p.make_links(kind, files.clone(), w, cx)));
            }
            sub
        });
    }
    if spec.archives {
        menu = menu
            .menu(tr("Распаковать сюда"), Box::new(ExtractHere))
            .menu(tr("Распаковать в папку"), Box::new(ExtractToFolder));
    }
    if spec.pack || spec.archives {
        menu = menu.menu(tr("Создать архив…"), Box::new(CreateArchive));
    }
    let has_images = files.iter().any(|p| is_rotatable_image(p));
    let has_dirs = files.iter().any(|p| p.is_dir());
    if ui.feat_tags || ui.feat_shelf || ui.feat_localsend || has_images || (ui.feat_disk_usage && has_dirs) {
        menu = menu.separator();
    }
    if ui.feat_tags {
        menu = menu.menu(tr("Цветные теги…"), Box::new(OpenTagPicker));
    }
    if ui.feat_shelf {
        menu = menu.menu(tr("Добавить на Полку"), Box::new(AddToShelf));
    }
    if ui.feat_localsend {
        menu = menu.menu(tr("Отправить через LocalSend…"), Box::new(OpenLocalSend));
    }
    if has_images {
        menu = menu.submenu(tr("Повернуть фото"), window, cx, |sub, _, _| {
            sub.menu(tr("Повернуть фото на 90° вправо"), Box::new(RotateImageCw))
                .menu(tr("Повернуть фото на 90° влево"), Box::new(RotateImageCcw))
        });
    }
    if ui.feat_disk_usage && has_dirs {
        menu = menu.menu(tr("Анализ диска (Treemap)…"), Box::new(OpenDiskUsage));
    }
    menu = menu.separator().menu(tr("Свойства"), Box::new(ShowProperties));
    if cfg!(windows) {
        menu = menu
            .separator()
            .item(pane_item(tr("Системное меню Windows…"), pane, |p, w, cx| p.show_system_menu(false, w, cx)));
    }
    menu
}
