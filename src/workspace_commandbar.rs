//! Dedicated GPUI view for the Workspace command bar.
//!
//! Keeping the command bar in its own `Entity` allows `PaneEvent::SelectionChanged`
//! (arrow-key cursor movement, selection changes) to redraw only the command bar,
//! status bar and preview without re-rendering the entire `Workspace` (title bar,
//! tabs, toolbar, sidebar, split tree).

use std::rc::Rc;

use super::*;
use crate::pane::{Group, ViewMode};
use crate::settings::{General, set_general};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::switch::Switch;

type PaneFn = fn(&mut FilePane, &mut Window, &mut Context<FilePane>);
type WorkspaceFn = fn(&mut Workspace, &mut Window, &mut Context<Workspace>);

fn change_general(f: impl FnOnce(&mut General), cx: &mut App) {
    let mut g = General::get(cx);
    f(&mut g);
    set_general(g, cx);
}

fn view_icon(mode: ViewMode) -> Lucide {
    match mode {
        ViewMode::Details => Lucide::Table2,
        ViewMode::List => Lucide::List,
        ViewMode::Cards => Lucide::LayoutList,
        ViewMode::Grid => Lucide::LayoutGrid,
        ViewMode::Columns => Lucide::Columns3,
        ViewMode::Timeline => Lucide::Images,
    }
}

// Width-budget constants in design pixels (before the UI scale).
const BAR_PADDING_PX: f32 = 16.;
const BAR_GAP_PX: f32 = 4.;
const ICON_BUTTON_PX: f32 = 28.;
const SEPARATOR_PX: f32 = 9.;
const LABEL_FONT_PX: f32 = 12.;
const LABEL_PADDING_PX: f32 = 16.;
const LABEL_ICON_PX: f32 = 16.;
const LABEL_INNER_GAP_PX: f32 = 4.;
const LABEL_CARET_PX: f32 = 12.;

fn char_width_em(c: char) -> f32 {
    if c.is_whitespace() {
        0.30
    } else if (c as u32) >= 0x2E80 {
        1.0
    } else if c.is_ascii_lowercase() || c.is_ascii_digit() {
        0.52
    } else if c.is_ascii_uppercase() {
        0.62
    } else if c.is_ascii() {
        0.34
    } else {
        // Cyrillic and other alphabets are wider than average ASCII.
        0.60
    }
}

/// Rough width of a label at the small button font size, designed to be
/// pure and deterministic so layout decisions can be tested without a window.
pub(super) fn estimated_text_width(label: &str) -> f32 {
    label.chars().map(char_width_em).sum::<f32>().max(1.) * LABEL_FONT_PX
}

/// Estimated button width: icon-only when `label` is `None`, otherwise icon,
/// padding, actual label length and optional dropdown caret.
pub(super) fn estimated_item_width(label: Option<&str>, caret: bool) -> f32 {
    match label {
        None => ICON_BUTTON_PX,
        Some(text) => (LABEL_PADDING_PX
            + LABEL_ICON_PX
            + LABEL_INNER_GAP_PX
            + estimated_text_width(text)
            + if caret { LABEL_CARET_PX } else { 0. })
        .max(ICON_BUTTON_PX),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CommandBarMode {
    /// Labels on primary and secondary actions.
    Full,
    /// Labels on primary actions, secondary actions icon-only.
    PrimaryLabels,
    /// All actions icon-only.
    Icons,
    /// Primary actions icon-only, secondary actions moved to the `…` menu.
    Compact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CommandBarItem {
    pub label: &'static str,
    pub primary: bool,
    pub caret: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandBarGroup {
    pub separator_after: bool,
    pub items: Vec<CommandBarItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandBarGroupPlan {
    pub show: bool,
    /// Aligned with the group's items: show the label next to the icon.
    pub labels: Vec<bool>,
    /// Aligned with the group's items: moved into the overflow menu.
    pub hidden: Vec<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CommandBarPlan {
    pub mode: CommandBarMode,
    pub groups: Vec<CommandBarGroupPlan>,
    pub width: f32,
}

fn plan_group(group: &CommandBarGroup, mode: CommandBarMode) -> CommandBarGroupPlan {
    let mut labels = Vec::with_capacity(group.items.len());
    let mut hidden = Vec::with_capacity(group.items.len());
    let mut show = false;
    for item in &group.items {
        let (label, hide) = match mode {
            CommandBarMode::Full => (true, false),
            CommandBarMode::PrimaryLabels => (item.primary, false),
            CommandBarMode::Icons => (false, false),
            CommandBarMode::Compact => (false, !item.primary),
        };
        labels.push(label);
        hidden.push(hide);
        show |= !hide;
    }
    CommandBarGroupPlan { show, labels, hidden }
}

fn measure_commandbar(
    groups: &[CommandBarGroup],
    mode: CommandBarMode,
    toolbar_px: f32,
    has_more: bool,
) -> CommandBarPlan {
    let plans: Vec<CommandBarGroupPlan> = groups.iter().map(|group| plan_group(group, mode)).collect();
    let mut width = BAR_PADDING_PX;
    let mut children = 0usize;
    for (group, plan) in groups.iter().zip(plans.iter()) {
        if !plan.show {
            continue;
        }
        for (item, (&label, &hidden)) in group.items.iter().zip(plan.labels.iter().zip(plan.hidden.iter())) {
            if hidden {
                continue;
            }
            width += estimated_item_width(label.then_some(item.label), label && item.caret);
            children += 1;
        }
    }
    let overflow_button = mode == CommandBarMode::Compact && !has_more;
    let tail = has_more || overflow_button;
    for (gi, (group, plan)) in groups.iter().zip(plans.iter()).enumerate() {
        if !plan.show || !group.separator_after {
            continue;
        }
        let has_later = plans.iter().skip(gi + 1).any(|plan| plan.show);
        if has_later || tail {
            width += SEPARATOR_PX;
            children += 1;
        }
    }
    if has_more || overflow_button {
        width += ICON_BUTTON_PX;
        children += 1;
    }
    // The flexible spacer and the configurable toolbar on the right.
    children += 2;
    if children > 1 {
        width += BAR_GAP_PX * (children - 1) as f32;
    }
    width += toolbar_px.max(0.);
    CommandBarPlan { mode, groups: plans, width }
}

/// Picks the richest progressive layout that fits `avail_px` (design pixels):
/// full labels, primary labels only, icons only, then compact overflow.
pub(super) fn compute_commandbar_layout(
    avail_px: f32,
    groups: &[CommandBarGroup],
    toolbar_px: f32,
    has_more: bool,
) -> CommandBarPlan {
    let avail = if avail_px.is_finite() { avail_px.max(0.) } else { 0. };
    for mode in [CommandBarMode::Full, CommandBarMode::PrimaryLabels, CommandBarMode::Icons] {
        let plan = measure_commandbar(groups, mode, toolbar_px, has_more);
        if plan.width <= avail {
            return plan;
        }
    }
    measure_commandbar(groups, CommandBarMode::Compact, toolbar_px, has_more)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarAction {
    New,
    Cut,
    Copy,
    Paste,
    Rename,
    Share,
    Delete,
    Sort,
    View,
    Restore,
    RestoreAll,
    DeletePermanent,
    EmptyTrash,
}

struct BarItemSpec {
    action: BarAction,
    label: &'static str,
    primary: bool,
    caret: bool,
}

struct BarGroupSpec {
    separator_after: bool,
    items: Vec<BarItemSpec>,
}

fn commandbar_groups(trash: bool) -> Vec<BarGroupSpec> {
    let mut groups = if trash {
        vec![
            BarGroupSpec {
                separator_after: true,
                items: vec![
                    BarItemSpec {
                        action: BarAction::Restore,
                        label: tr("Восстановить"),
                        primary: true,
                        caret: false,
                    },
                    BarItemSpec {
                        action: BarAction::RestoreAll,
                        label: tr("Восстановить всё"),
                        primary: false,
                        caret: false,
                    },
                ],
            },
            BarGroupSpec {
                separator_after: true,
                items: vec![
                    BarItemSpec {
                        action: BarAction::DeletePermanent,
                        label: tr("Удалить навсегда"),
                        primary: true,
                        caret: false,
                    },
                    BarItemSpec {
                        action: BarAction::EmptyTrash,
                        label: tr("Очистить корзину"),
                        primary: false,
                        caret: false,
                    },
                ],
            },
        ]
    } else {
        vec![
            BarGroupSpec {
                separator_after: true,
                items: vec![BarItemSpec {
                    action: BarAction::New,
                    label: tr("Создать"),
                    primary: true,
                    caret: true,
                }],
            },
            BarGroupSpec {
                separator_after: true,
                items: vec![
                    BarItemSpec {
                        action: BarAction::Cut,
                        label: tr("Вырезать"),
                        primary: true,
                        caret: false,
                    },
                    BarItemSpec {
                        action: BarAction::Copy,
                        label: tr("Копировать"),
                        primary: true,
                        caret: false,
                    },
                    BarItemSpec {
                        action: BarAction::Paste,
                        label: tr("Вставить"),
                        primary: true,
                        caret: false,
                    },
                    BarItemSpec {
                        action: BarAction::Rename,
                        label: tr("Переименовать"),
                        primary: false,
                        caret: false,
                    },
                    BarItemSpec {
                        action: BarAction::Share,
                        label: tr("Поделиться"),
                        primary: false,
                        caret: true,
                    },
                    BarItemSpec {
                        action: BarAction::Delete,
                        label: tr("Удалить"),
                        primary: true,
                        caret: false,
                    },
                ],
            },
        ]
    };
    groups.push(BarGroupSpec {
        separator_after: true,
        items: vec![
            BarItemSpec {
                action: BarAction::Sort,
                label: tr("Сортировка"),
                primary: false,
                caret: true,
            },
            BarItemSpec {
                action: BarAction::View,
                label: tr("Вид"),
                primary: false,
                caret: true,
            },
        ],
    });
    groups
}

fn sort_menu_items(
    mut menu: PopupMenu,
    pane: Entity<FilePane>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let ((col, desc), group, trash) = {
        let p = pane.read(cx);
        (p.shown_sort(), p.group(), p.in_trash())
    };
    for (c, name) in pane::COLUMNS.iter().enumerate() {
        let p = pane.clone();
        let name = match c {
            pane::COL_MODIFIED if trash => tr("Удалён"),
            pane::COL_TYPE if trash => tr("Откуда"),
            _ => tr(name),
        };
        menu = menu.item(
            PopupMenuItem::new(name)
                .checked(c == col)
                .on_click(move |_, _, cx| p.update(cx, |p, cx| p.sort_as(c, desc, cx))),
        );
    }
    menu = menu.separator();
    for (label, down) in [(tr("По возрастанию"), false), (tr("По убыванию"), true)] {
        let p = pane.clone();
        menu = menu.item(
            PopupMenuItem::new(label)
                .checked(desc == down)
                .on_click(move |_, _, cx| p.update(cx, |p, cx| p.sort_as(col, down, cx))),
        );
    }
    let pane = pane.clone();
    let icon = Some(Lucide::Layers.into());
    menu.separator().submenu_with_icon(icon, tr("Группы"), window, cx, move |mut sub, _, _| {
        for g in Group::ALL {
            let p = pane.clone();
            sub = sub.item(PopupMenuItem::new(g.label()).checked(g == group).on_click(move |_, _, cx| {
                p.update(cx, |p, cx| p.update_view(cx, |_, cur| *cur = g))
            }));
        }
        sub
    })
}

fn share_menu_items(
    mut menu: PopupMenu,
    pane: Entity<FilePane>,
    localsend: bool,
    shelf: bool,
    focus: FocusHandle,
    _cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    menu = menu.action_context(focus).min_w(crate::ui::s(240.));
    if cfg!(windows) {
        let p = pane.clone();
        menu = menu.item(PopupMenuItem::new(tr("Окно «Поделиться» Windows")).icon(Lucide::Share2).on_click(
            move |_, window, cx| {
                let files = p.read(cx).selected_paths();
                if let Err(e) = ops::share(&files) {
                    window.push_notification(crate::i18n::say(&e), cx);
                }
            },
        ));
    }
    if localsend {
        menu = menu.menu_with_icon(tr("LocalSend (LAN)"), Lucide::Send, Box::new(OpenLocalSend));
    }
    menu = menu.menu_with_icon(tr("Копировать путь"), Lucide::Link, Box::new(pane::CopyPath));
    if shelf {
        menu = menu.menu_with_icon(tr("Добавить на полку"), Lucide::Layers, Box::new(pane::AddToShelf));
    }
    menu
}

fn view_menu_items(
    mut menu: PopupMenu,
    pane: Entity<FilePane>,
    ws: WeakEntity<Workspace>,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let (mode, zoom) = {
        let p = pane.read(cx);
        (p.view_mode(), p.zoom())
    };
    let g = General::get(cx);
    let (dual, previewing) = ws
        .upgrade()
        .map(|ws| {
            let ws = ws.read(cx);
            (ws.tabs[ws.active].right.is_some(), ws.preview.is_some())
        })
        .unwrap_or((false, false));
    for m in [
        ViewMode::Details,
        ViewMode::List,
        ViewMode::Cards,
        ViewMode::Grid,
        ViewMode::Columns,
        ViewMode::Timeline,
    ] {
        let p = pane.clone();
        menu = menu.item(
            PopupMenuItem::new(m.label())
                .icon(view_icon(m))
                .checked(m == mode)
                .on_click(move |_, _, cx| {
                    p.update(cx, |p, cx| p.set_view_mode(m, cx));
                }),
        );
    }
    let p_reset = pane.clone();
    menu = menu
        .separator()
        .item(
            PopupMenuItem::new(trf("Размер значков: {} пикс.", &[&crate::pane::zoom_px(zoom)]))
                .icon(Lucide::RotateCcw)
                .on_click(move |_, _, cx| {
                    p_reset.update(cx, |p, cx| p.set_zoom(crate::pane::DEFAULT_ZOOM, cx));
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new(tr("Скрытые файлы"))
                .checked(g.show_hidden)
                .on_click(|_, _, cx| change_general(|g| g.show_hidden = !g.show_hidden, cx)),
        )
        .item(
            PopupMenuItem::new(tr("Расширения имён файлов"))
                .checked(g.show_extensions)
                .on_click(|_, _, cx| change_general(|g| g.show_extensions = !g.show_extensions, cx)),
        )
        .item(
            PopupMenuItem::new(tr("Размеры папок"))
                .checked(g.folder_sizes)
                .on_click(|_, _, cx| change_general(|g| g.folder_sizes = !g.folder_sizes, cx)),
        )
        .item(
            PopupMenuItem::new(tr("Сетка для папок с фото и видео"))
                .checked(g.adaptive_view)
                .on_click(|_, _, cx| change_general(|g| g.adaptive_view = !g.adaptive_view, cx)),
        )
        .separator();
    let ws_dual = ws.clone();
    let ws_preview = ws.clone();
    let ws_shelf = ws;
    menu = menu
        .item(PopupMenuItem::new(tr("Две панели")).checked(dual).on_click(move |_, window, cx| {
            let _ = ws_dual.update(cx, |this, cx| this.on_toggle_dual(&ToggleDual, window, cx));
        }))
        .item(
            PopupMenuItem::new(tr("Предпросмотр"))
                .checked(previewing)
                .on_click(move |_, window, cx| {
                    let _ = ws_preview.update(cx, |this, cx| this.on_toggle_preview(&TogglePreview, window, cx));
                }),
        );
    if g.ui.feat_shelf {
        menu = menu.item(PopupMenuItem::new(tr("Полка")).icon(Lucide::Layers).on_click(
            move |_, window, cx| {
                let _ = ws_shelf.update(cx, |this, cx| this.on_open_shelf(&OpenShelf, window, cx));
            },
        ));
    }
    menu
}

pub(super) struct CommandBarView {
    ws: WeakEntity<Workspace>,
    _subs: Vec<Subscription>,
}

impl CommandBarView {
    pub(super) fn new(ws: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        let weak = ws.downgrade();
        let signals = crate::signals::entity(cx);
        let subs = vec![
            cx.observe(&ws, |_, _, cx| cx.notify()),
            cx.observe(&signals, |_, _, cx| cx.notify()),
        ];
        Self { ws: weak, _subs: subs }
    }

    /// An icon button that runs `f` on the active pane, optionally with a label.
    fn pane_button(
        &self,
        ws_entity: &Entity<Workspace>,
        id: &'static str,
        icon: Lucide,
        tip: String,
        label: &'static str,
        show_label: bool,
        on: bool,
        f: PaneFn,
        cx: &App,
    ) -> Button {
        let pane = ws_entity.read(cx).pane().clone();
        Button::new(id)
            .ghost()
            .small()
            .icon(icon)
            .when(show_label, |b| b.label(label))
            .named_tooltip(tip)
            .disabled(!on)
            .on_click(move |_, window, cx| {
                pane.update(cx, |p, cx| {
                    p.focus(window, cx);
                    f(p, window, cx);
                })
            })
    }

    fn render_command_bar(
        &self,
        ws_entity: &Entity<Workspace>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let _part = crate::perf::part("commands");
        let (cmd_ctx, empty, border) = {
            let ws = ws_entity.read(cx);
            let pane = ws.pane().read(cx);
            (ws.command_ctx(cx), pane.is_empty(), cx.theme().border)
        };
        let ui = cmd_ctx.ui.clone();
        let trash = cmd_ctx.in_trash;
        let has_rows = cmd_ctx.caps.has(crate::location::LocationCaps::ROWS);
        let can_mkdir = crate::commands::availability("NewFolder", &cmd_ctx).is_enabled();
        let can_paste = crate::commands::availability("PasteFiles", &cmd_ctx).is_enabled();
        let can_cut = crate::commands::availability("CutFiles", &cmd_ctx).is_enabled();
        let can_copy = crate::commands::availability("CopyFiles", &cmd_ctx).is_enabled();
        let can_rename = crate::commands::availability("Rename", &cmd_ctx).is_enabled();
        let can_delete = crate::commands::availability("DeleteToTrash", &cmd_ctx).is_enabled();
        let any = cmd_ctx.selection_count > 0 && has_rows;
        let (toolbar_items, toolbar_px) = self.render_toolbar_items(ws_entity, can_mkdir, cx);
        let groups = commandbar_groups(trash);
        let planner_groups: Vec<CommandBarGroup> = groups
            .iter()
            .map(|group| CommandBarGroup {
                separator_after: group.separator_after,
                items: group
                    .items
                    .iter()
                    .map(|item| CommandBarItem { label: item.label, primary: item.primary, caret: item.caret })
                    .collect(),
            })
            .collect();
        let avail_px = f32::from(window.viewport_size().width) / crate::ui::scale();
        let has_more = true;
        let plan = compute_commandbar_layout(avail_px, &planner_groups, toolbar_px, has_more);
        let sep = move || {
            div()
                .w(px(1.))
                .h(crate::ui::s(18.))
                .mx_0p5()
                .flex_shrink_0()
                .bg(border.opacity(0.6))
        };
        let tip = |text: &'static str, action: &str, cx: &App| {
            let av = crate::commands::availability(action, &cmd_ctx);
            if let Some(reason) = av.disabled_reason() {
                return format!("{text} ({})", tr(reason));
            }
            let key = keymap::shortcut(action, cx);
            if key.is_empty() { text.to_string() } else { format!("{text}  {key}") }
        };
        let mut overflow_actions = Vec::new();
        let mut actions: Vec<AnyElement> = Vec::new();
        for (gi, group) in groups.iter().enumerate() {
            let group_plan = &plan.groups[gi];
            if !group_plan.show {
                for (item, &hidden) in group.items.iter().zip(group_plan.hidden.iter()) {
                    if hidden {
                        overflow_actions.push(item.action);
                    }
                }
                continue;
            }
            for (item, (&label, &hidden)) in group
                .items
                .iter()
                .zip(group_plan.labels.iter().zip(group_plan.hidden.iter()))
            {
                if hidden {
                    overflow_actions.push(item.action);
                    continue;
                }
                let element = match item.action {
                    BarAction::New => self
                        .render_new_menu(ws_entity, can_mkdir, label, ui.feat_new_file, cx)
                        .into_any_element(),
                    BarAction::Cut => self
                        .pane_button(
                            ws_entity,
                            "cb-cut",
                            Lucide::Scissors,
                            tip(tr("Вырезать"), "CutFiles", cx),
                            tr("Вырезать"),
                            label,
                            can_cut,
                            |p, w, cx| p.on_cut(&pane::CutFiles, w, cx),
                            cx,
                        )
                        .into_any_element(),
                    BarAction::Copy => self
                        .pane_button(
                            ws_entity,
                            "cb-copy",
                            Lucide::Copy,
                            tip(tr("Копировать"), "CopyFiles", cx),
                            tr("Копировать"),
                            label,
                            can_copy,
                            |p, w, cx| p.on_copy(&pane::CopyFiles, w, cx),
                            cx,
                        )
                        .into_any_element(),
                    BarAction::Paste => self
                        .pane_button(
                            ws_entity,
                            "cb-paste",
                            Lucide::ClipboardPaste,
                            tip(tr("Вставить"), "PasteFiles", cx),
                            tr("Вставить"),
                            label,
                            can_paste,
                            |p, w, cx| p.on_paste(&pane::PasteFiles, w, cx),
                            cx,
                        )
                        .into_any_element(),
                    BarAction::Rename => self
                        .pane_button(
                            ws_entity,
                            "cb-rename",
                            Lucide::Pencil,
                            tip(tr("Переименовать"), "Rename", cx),
                            tr("Переименовать"),
                            label,
                            can_rename,
                            |p, w, cx| p.on_rename(&pane::Rename, w, cx),
                            cx,
                        )
                        .into_any_element(),
                    BarAction::Share => self
                        .render_share_menu(ws_entity, any, &ui, label, cx)
                        .into_any_element(),
                    BarAction::Delete => self
                        .pane_button(
                            ws_entity,
                            "cb-delete",
                            Lucide::Trash,
                            tip(tr("Удалить"), "DeleteToTrash", cx),
                            tr("Удалить"),
                            label,
                            can_delete,
                            |p, w, cx| p.on_delete(&pane::DeleteToTrash, w, cx),
                            cx,
                        )
                        .into_any_element(),
                    BarAction::Sort => self
                        .render_sort_menu(ws_entity, has_rows, label, cx)
                        .into_any_element(),
                    BarAction::View => self.render_view_popover(ws_entity, label, cx).into_any_element(),
                    BarAction::Restore => self
                        .pane_button(
                            ws_entity,
                            "cb-restore",
                            Lucide::Undo2,
                            tr("Восстановить").to_string(),
                            tr("Восстановить"),
                            label,
                            any,
                            |p, w, cx| p.trash_restore(false, w, cx),
                            cx,
                        )
                        .into_any_element(),
                    BarAction::RestoreAll => self
                        .pane_button(
                            ws_entity,
                            "cb-restore-all",
                            Lucide::RotateCcw,
                            tr("Восстановить всё").to_string(),
                            tr("Восстановить всё"),
                            label,
                            !empty,
                            |p, w, cx| p.trash_restore(true, w, cx),
                            cx,
                        )
                        .into_any_element(),
                    BarAction::DeletePermanent => self
                        .pane_button(
                            ws_entity,
                            "cb-delete",
                            Lucide::Trash,
                            tr("Удалить навсегда").to_string(),
                            tr("Удалить навсегда"),
                            label,
                            any,
                            |p, w, cx| p.on_delete_permanently(&pane::DeletePermanently, w, cx),
                            cx,
                        )
                        .into_any_element(),
                    BarAction::EmptyTrash => self
                        .pane_button(
                            ws_entity,
                            "cb-empty",
                            Lucide::PackageOpen,
                            tr("Очистить корзину").to_string(),
                            tr("Очистить корзину"),
                            label,
                            !empty,
                            |p, w, cx| p.trash_empty(w, cx),
                            cx,
                        )
                        .into_any_element(),
                };
                actions.push(element);
            }
            let tail_overflow = !has_more && plan.mode == CommandBarMode::Compact;
            let has_later = plan.groups.iter().skip(gi + 1).any(|group| group.show);
            if group.separator_after && (has_later || has_more || tail_overflow) {
                actions.push(sep().into_any_element());
            }
        }
        let bar = h_flex()
            .id("command-bar")
            .debug_selector(|| "command-bar".into())
            .h(crate::ui::s(36.))
            .flex_shrink_0()
            .w_full()
            .px_2()
            .gap_1()
            .items_center()
            .overflow_hidden()
            .border_b_1()
            .border_color(border.opacity(0.6))
            .child(
                h_flex()
                    .id("command-bar-actions")
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .items_center()
                    .overflow_x_scroll()
                    .children(actions)
                    .child(self.render_more_menu(ws_entity, &overflow_actions, cx)),
            );
        bar.child(toolbar_items).into_any_element()
    }

    /// Configurable action buttons of the toolbar, in the order of
    /// `General.ui.toolbar.items`. Navigation, the address bar and search stay
    /// anchored in the main toolbar and are skipped here.
    fn render_toolbar_items(&self, ws_entity: &Entity<Workspace>, folder: bool, cx: &App) -> (Div, f32) {
        use folderfox_core::toolbar::ToolbarItem;

        let (ui, dual, previewing, border, pane) = {
            let ws = ws_entity.read(cx);
            (
                General::get(cx).ui,
                ws.tabs[ws.active].right.is_some(),
                ws.preview.is_some(),
                cx.theme().border,
                ws.pane().clone(),
            )
        };
        let tip = |text: &'static str, action: &str, cx: &App| {
            let key = keymap::shortcut(action, cx);
            if key.is_empty() { text.to_string() } else { format!("{text}  {key}") }
        };
        let mut row = h_flex().gap_1().items_center().flex_shrink_0();
        let mut has_item = false;
        let mut pending_sep = false;
        let mut toolbar_px = 0.;
        let mut child_count = 0usize;
        for (ix, item) in ui.toolbar.items.iter().enumerate() {
            if matches!(item, ToolbarItem::Separator) {
                if has_item {
                    pending_sep = true;
                }
                continue;
            }
            let visible = match item {
                ToolbarItem::NavButtons | ToolbarItem::AddressBar | ToolbarItem::SearchBox | ToolbarItem::Separator => false,
                ToolbarItem::DiskUsage => ui.feat_disk_usage,
                ToolbarItem::Shelf => ui.feat_shelf,
                ToolbarItem::Duplicates => ui.feat_dupes,
                ToolbarItem::Terminal => ui.feat_terminal,
                ToolbarItem::LocalSend => ui.feat_localsend,
                _ => true,
            };
            if !visible {
                continue;
            }
            if pending_sep {
                row = row.child(
                    div()
                        .w(px(1.))
                        .h(crate::ui::s(18.))
                        .mx_0p5()
                        .flex_shrink_0()
                        .bg(border.opacity(0.6)),
                );
                toolbar_px += SEPARATOR_PX;
                child_count += 1;
                pending_sep = false;
            }
            has_item = true;
            let custom_label = match item {
                ToolbarItem::Custom(btn) => Some(if btn.label.trim().is_empty() {
                    tr("Своя кнопка").to_string()
                } else {
                    btn.label.clone()
                }),
                _ => None,
            };
            toolbar_px += match &custom_label {
                Some(label) => estimated_item_width(Some(label.as_str()), false),
                None => ICON_BUTTON_PX,
            };
            child_count += 1;
            match item {
                ToolbarItem::NavButtons | ToolbarItem::AddressBar | ToolbarItem::SearchBox | ToolbarItem::Separator => {}
                ToolbarItem::NewFolder => {
                    let pane = pane.clone();
                    row = row.child(
                        Button::new(("toolbar-new-folder", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::FolderPlus)
                            .named_tooltip(tip(tr("Новая папка"), "NewFolder", cx))
                            .disabled(!folder)
                            .on_click(move |_, window, cx| {
                                pane.update(cx, |p, cx| p.on_new_folder(&pane::NewFolder, window, cx));
                            }),
                    );
                }
                ToolbarItem::DualPane => {
                    let ws = self.ws.clone();
                    row = row.child(
                        Button::new(("toolbar-dual", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Columns2)
                            .selected(dual)
                            .named_tooltip(tip(tr("Две панели"), "ToggleDual", cx))
                            .on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |this, cx| this.on_toggle_dual(&ToggleDual, window, cx));
                            }),
                    );
                }
                ToolbarItem::Preview => {
                    let ws = self.ws.clone();
                    row = row.child(
                        Button::new(("toolbar-preview", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Eye)
                            .selected(previewing)
                            .named_tooltip(tip(tr("Предпросмотр"), "TogglePreview", cx))
                            .on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |this, cx| this.on_toggle_preview(&TogglePreview, window, cx));
                            }),
                    );
                }
                ToolbarItem::DiskUsage if ui.feat_disk_usage => {
                    let ws = self.ws.clone();
                    row = row.child(
                        Button::new(("toolbar-disk-usage", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::ChartPie)
                            .named_tooltip(tip(tr("Анализ диска"), "OpenDiskUsage", cx))
                            .on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |this, cx| this.on_open_disk_usage(&OpenDiskUsage, window, cx));
                            }),
                    );
                }
                ToolbarItem::Shelf if ui.feat_shelf => {
                    let ws = self.ws.clone();
                    row = row.child(
                        Button::new(("toolbar-shelf", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Layers)
                            .named_tooltip(tip(tr("Полка"), "OpenShelf", cx))
                            .on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |this, cx| this.on_open_shelf(&OpenShelf, window, cx));
                            }),
                    );
                }
                ToolbarItem::Duplicates if ui.feat_dupes => {
                    let ws = self.ws.clone();
                    row = row.child(
                        Button::new(("toolbar-duplicates", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Files)
                            .named_tooltip(tip(tr("Поиск дубликатов"), "FindDuplicates", cx))
                            .on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |this, cx| this.on_find_duplicates(&FindDuplicates, window, cx));
                            }),
                    );
                }
                ToolbarItem::Terminal if ui.feat_terminal => {
                    let ws = self.ws.clone();
                    row = row.child(
                        Button::new(("toolbar-terminal", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Terminal)
                            .named_tooltip(tip(tr("Терминал"), "OpenTerminal", cx))
                            .on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |this, cx| this.on_open_terminal(&OpenTerminal, window, cx));
                            }),
                    );
                }
                ToolbarItem::OpenEditor => {
                    let ws = self.ws.clone();
                    row = row.child(
                        Button::new(("toolbar-editor", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Code)
                            .named_tooltip(tr("Открыть в редакторе"))
                            .on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |this, cx| {
                                    let command = General::get(cx).editor;
                                    if command.trim().is_empty() {
                                        window.push_notification(tr("Редактор не задан"), cx);
                                        return;
                                    }
                                    let (path, selected) = {
                                        let p = this.pane().read(cx);
                                        (p.path.clone(), p.selected_paths())
                                    };
                                    cx.spawn_in(window, async move |_, cx| {
                                        let result = cx
                                            .background_spawn(async move {
                                                let targets = if selected.is_empty() {
                                                    match fs::local_folder(&path) {
                                                        Some(folder) => vec![folder],
                                                        None => {
                                                            return Err(tr(
                                                                "Команда запускается только в папках на этом компьютере",
                                                            )
                                                            .to_string());
                                                        }
                                                    }
                                                } else {
                                                    selected
                                                };
                                                crate::devtools::open_editor(&command, &targets)
                                            })
                                            .await;
                                        if let Err(e) = result {
                                            let _ = cx.update(|window, cx| {
                                                window.push_notification(crate::i18n::say(&e), cx)
                                            });
                                        }
                                    })
                                    .detach();
                                });
                            }),
                    );
                }
                ToolbarItem::LocalSend if ui.feat_localsend => {
                    let ws = self.ws.clone();
                    row = row.child(
                        Button::new(("toolbar-localsend", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Send)
                            .named_tooltip(tr("LocalSend (LAN)"))
                            .on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |this, cx| this.on_open_localsend(&OpenLocalSend, window, cx));
                            }),
                    );
                }
                ToolbarItem::Settings => {
                    let ws = self.ws.clone();
                    row = row.child(
                        Button::new(("toolbar-settings", ix))
                            .ghost()
                            .small()
                            .icon(IconName::Settings)
                            .named_tooltip(tip(tr("Настройки"), "OpenSettings", cx))
                            .on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |this, cx| this.on_open_settings(&OpenSettings, window, cx));
                            }),
                    );
                }
                ToolbarItem::Custom(btn) => {
                    let btn = btn.clone();
                    let label: SharedString = custom_label.unwrap_or_else(|| tr("Своя кнопка").to_string()).into();
                    let tooltip = if btn.command.trim().is_empty() {
                        tr("Своя кнопка").to_string()
                    } else {
                        format!("{} — {}", label, btn.command)
                    };
                    let ws = self.ws.clone();
                    row = row.child(
                        Button::new(("toolbar-custom", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Terminal)
                            .label(label)
                            .named_tooltip(tooltip)
                            .on_click(move |_, window, cx| {
                                let btn = btn.clone();
                                let _ = ws.update(cx, |this, cx| {
                                    let (path, selected) = {
                                        let p = this.pane().read(cx);
                                        (p.path.clone(), p.selected_paths())
                                    };
                                    let program = btn.command.trim().to_string();
                                    if program.is_empty() {
                                        window.push_notification(tr("Укажите команду"), cx);
                                        return;
                                    }
                                    let btn_args = btn.args.clone();
                                    cx.spawn_in(window, async move |_, cx| {
                                        let result = cx
                                            .background_spawn(async move {
                                                let Some(folder) = fs::local_folder(&path) else {
                                                    return Err(tr(
                                                        "Команда запускается только в папках на этом компьютере",
                                                    )
                                                    .to_string());
                                                };
                                                let args = folderfox_core::toolbar::ToolbarLayout::expand_button_args(
                                                    &btn_args,
                                                    &folder,
                                                    &selected,
                                                );
                                                let mut cmd = std::process::Command::new(&program);
                                                cmd.args(&args).current_dir(&folder);
                                                let mut child = cmd.spawn().map_err(|e| {
                                                    trf(
                                                        "Не удалось запустить «{}»: {}",
                                                        &[&program, &crate::i18n::say(&e)],
                                                    )
                                                })?;
                                                std::thread::spawn(move || {
                                                    let _ = child.wait();
                                                });
                                                Ok::<(), String>(())
                                            })
                                            .await;
                                        if let Err(e) = result {
                                            let _ = cx.update(|window, cx| window.push_notification(e, cx));
                                        }
                                    })
                                    .detach();
                                });
                            }),
                    );
                }
                _ => {}
            }
        }
        if child_count > 1 {
            toolbar_px += BAR_GAP_PX * (child_count - 1) as f32;
        }
        (row, toolbar_px)
    }

    fn render_new_menu(
        &self,
        ws_entity: &Entity<Workspace>,
        on: bool,
        words: bool,
        files: bool,
        cx: &App,
    ) -> impl IntoElement {
        let pane = ws_entity.read(cx).pane().clone();
        Button::new("cb-new")
            .ghost()
            .small()
            .icon(IconName::Plus)
            .when(words, |b| b.label(tr("Создать")))
            .tooltip(tr("Новая папка или файл"))
            .disabled(!on)
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                let p = pane.clone();
                let mut menu = menu.min_w(crate::ui::s(220.)).item(
                    PopupMenuItem::new(tr("Папка"))
                        .icon(Lucide::FolderPlus)
                        .on_click(move |_, window, cx| p.update(cx, |p, cx| p.on_new_folder(&pane::NewFolder, window, cx))),
                );
                if !files {
                    return menu;
                }
                let item = |label: SharedString, icon: Lucide, kind: crate::new_file::Kind| {
                    let p = pane.clone();
                    PopupMenuItem::new(label).icon(icon).on_click(move |_, window, cx| {
                        let kind = kind.clone();
                        p.update(cx, |p, cx| p.new_file(kind, window, cx))
                    })
                };
                menu = menu.separator();
                for (i, (label, name, _)) in crate::new_file::BUILTIN.iter().enumerate() {
                    let text = name.ends_with(".txt") || name.ends_with(".md");
                    let icon = if text { Lucide::FileText } else { Lucide::File };
                    menu = menu.item(item(tr(label).into(), icon, crate::new_file::Kind::Builtin(i)));
                }
                let templates = crate::new_file::templates();
                if !templates.is_empty() {
                    menu = menu.separator();
                }
                for t in templates {
                    let label = crate::new_file::template_label(&t).into();
                    menu = menu.item(item(label, Lucide::File, crate::new_file::Kind::Template(t)));
                }
                menu
            })
    }

    fn render_share_menu(
        &self,
        ws_entity: &Entity<Workspace>,
        on: bool,
        ui: &crate::settings::UiConfig,
        show_label: bool,
        cx: &App,
    ) -> impl IntoElement {
        let pane = ws_entity.read(cx).pane().clone();
        let focus = pane.read(cx).focus_handle();
        let (localsend, shelf) = (ui.feat_localsend, ui.feat_shelf);
        Button::new("cb-share")
            .ghost()
            .small()
            .icon(Lucide::Share2)
            .when(show_label, |b| b.label(tr("Поделиться")))
            .named_tooltip(tr("Поделиться"))
            .disabled(!on)
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, cx| {
                share_menu_items(menu, pane.clone(), localsend, shelf, focus.clone(), cx)
            })
    }

    fn render_sort_menu(&self, ws_entity: &Entity<Workspace>, on: bool, show_label: bool, cx: &App) -> impl IntoElement {
        let pane = ws_entity.read(cx).pane().clone();
        Button::new("cb-sort")
            .ghost()
            .small()
            .icon(Lucide::ArrowUpDown)
            .when(show_label, |b| b.label(tr("Сортировка")))
            .tooltip(tr("Порядок и группы"))
            .disabled(!on)
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, window, cx| {
                sort_menu_items(menu.min_w(crate::ui::s(220.)), pane.clone(), window, cx)
            })
    }

    /// The View button: the kinds of view as tiles, the size and the
    /// switches that belong to the layout.
    fn render_view_popover(
        &self,
        ws_entity: &Entity<Workspace>,
        words: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let view_mode = ws_entity.read(cx).pane().read(cx).view_mode();
        let this = cx.entity();
        Popover::new("view-popover")
            .default_open(super::commands::debug_opens("view"))
            .anchor(Anchor::TopLeft)
            .trigger(
                Button::new("cb-view")
                    .ghost()
                    .small()
                    .icon(view_icon(view_mode))
                    .when(words, |b| b.label(tr("Вид")))
                    .tooltip(tr("Вид, размер и панели"))
                    .dropdown_caret(true),
            )
            .content(move |_, _, cx| this.update(cx, |this, cx| this.view_options(cx)))
    }

    fn view_options(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(ws_entity) = self.ws.upgrade() else {
            return div().into_any_element();
        };
        let (dual, previewing) = {
            let ws = ws_entity.read(cx);
            (ws.tabs[ws.active].right.is_some(), ws.preview.is_some())
        };
        let theme = cx.theme();
        let (fg, muted, hover, active, primary, border) = (
            theme.foreground,
            theme.muted_foreground,
            theme.list_hover,
            theme.list_active,
            theme.primary,
            theme.border,
        );
        let g = General::get(cx);
        let (mode, zoom) = {
            let ws = ws_entity.read(cx);
            let pane = ws.pane().read(cx);
            (pane.view_mode(), pane.zoom())
        };
        let ws_weak = self.ws.clone();
        let tile = |i: usize, m: ViewMode| {
            let on = m == mode;
            v_flex()
                .id(("view-tile", i))
                .flex_1()
                .min_w_0()
                .py_2()
                .px_1()
                .gap_1()
                .items_center()
                .rounded_md()
                .border_1()
                .cursor_pointer()
                .text_xs()
                .when(on, |d| d.bg(active).border_color(primary.opacity(0.45)).text_color(fg).font_weight(FontWeight::MEDIUM))
                .when(!on, |d| d.border_color(transparent_black()).text_color(muted).hover(move |s| s.bg(hover)))
                .child(Icon::new(view_icon(m)).size_4().when(on, |i| i.text_color(primary)))
                .child(div().truncate().child(m.label()))
                .on_click({
                    let ws = ws_weak.clone();
                    move |_, _, cx| {
                        let _ = ws.update(cx, |this, cx| {
                            this.pane().clone().update(cx, |p, cx| p.set_view_mode(m, cx));
                            cx.notify();
                        });
                    }
                })
        };
        let row_top = h_flex()
            .w_full()
            .gap_1()
            .child(tile(0, ViewMode::Details))
            .child(tile(1, ViewMode::List))
            .child(tile(2, ViewMode::Cards));
        let row_bottom = h_flex()
            .w_full()
            .gap_1()
            .child(tile(3, ViewMode::Grid))
            .child(tile(4, ViewMode::Columns))
            .child(tile(5, ViewMode::Timeline));
        let tiles = v_flex().w_full().gap_1().child(row_top).child(row_bottom);
        let max = crate::pane::ZOOM_MAX;
        let ws_size = self.ws.clone();
        let size = h_flex()
            .gap_2()
            .px_1()
            .items_center()
            .child(div().flex_1().text_sm().child(tr("Размер значков")))
            .child(crate::ui::slider(
                "view-size",
                zoom / max,
                crate::ui::s(150.),
                Rc::new(move |frac, _, cx| {
                    let level = crate::pane::snap_zoom(frac * max);
                    let _ = ws_size.update(cx, |this, cx| {
                        this.pane().clone().update(cx, |p, cx| p.set_zoom(level, cx));
                        cx.notify();
                    });
                }),
                None,
                cx,
            ))
            .child(
                div()
                    .min_w(crate::ui::s(56.))
                    .flex_shrink_0()
                    .text_right()
                    .text_xs()
                    .text_color(muted)
                    .child(trf("{} пикс.", &[&crate::pane::zoom_px(zoom)])),
            );
        let line = || div().h(px(1.)).w_full().bg(border.opacity(0.6));
        let row = |id: &'static str, label: &'static str, on: bool| {
            let text = h_flex()
                .id(ElementId::Name(SharedString::from(format!("row-{id}"))))
                .px_1()
                .h(crate::ui::s(28.))
                .rounded_sm()
                .items_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(div().flex_1().text_sm().child(label));
            (text, Switch::new(id).small().checked(on))
        };
        let setting = |id: &'static str, label: &'static str, on: bool, f: fn(&mut General)| {
            let (text, switch) = row(id, label, on);
            text.on_click(move |_, _, cx| change_general(f, cx)).child(switch)
        };
        let (dual_row, dual_switch) = row("vo-dual", tr("Две панели"), dual);
        let (preview_row, preview_switch) = row("vo-preview", tr("Предпросмотр"), previewing);
        let ws_dual = self.ws.clone();
        let ws_preview = self.ws.clone();
        let ws_shelf = self.ws.clone();
        let shelf_count = crate::shelf::count(cx);
        v_flex()
            .w(crate::ui::s(350.))
            .gap_2()
            .child(tiles)
            .child(size)
            .child(line())
            .child(
                v_flex()
                    .child(setting("vo-hidden", tr("Скрытые файлы"), g.show_hidden, |g| g.show_hidden = !g.show_hidden))
                    .child(setting("vo-ext", tr("Расширения имён файлов"), g.show_extensions, |g| {
                        g.show_extensions = !g.show_extensions
                    }))
                    .child(setting("vo-sizes", tr("Размеры папок"), g.folder_sizes, |g| g.folder_sizes = !g.folder_sizes))
                    .child(setting("vo-adaptive", tr("Сетка для папок с фото и видео"), g.adaptive_view, |g| {
                        g.adaptive_view = !g.adaptive_view
                    })),
            )
            .child(line())
            .child(
                v_flex()
                    .child(
                        dual_row
                            .on_click(move |_, window, cx| {
                                let _ = ws_dual.update(cx, |this, cx| {
                                    this.on_toggle_dual(&ToggleDual, window, cx);
                                });
                            })
                            .child(dual_switch),
                    )
                    .child(
                        preview_row
                            .on_click(move |_, window, cx| {
                                let _ = ws_preview.update(cx, |this, cx| {
                                    this.on_toggle_preview(&TogglePreview, window, cx);
                                });
                            })
                            .child(preview_switch),
                    )
                    .when(g.ui.feat_shelf, |d| {
                        d.child(
                            h_flex()
                                .id("row-vo-shelf")
                                .px_1()
                                .h(crate::ui::s(28.))
                                .rounded_sm()
                                .items_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .child(div().flex_1().text_sm().child(tr("Полка")))
                                .when(shelf_count > 0, |r| {
                                    r.child(div().text_xs().text_color(muted).child(shelf_count.to_string()))
                                })
                                .on_click(move |_, window, cx| {
                                    let _ = ws_shelf.update(cx, |this, cx| {
                                        this.on_open_shelf(&OpenShelf, window, cx);
                                    });
                                }),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_more_menu(&self, ws_entity: &Entity<Workspace>, overflow: &[BarAction], cx: &App) -> impl IntoElement {
        let ws = self.ws.clone();
        let (dual, per_pane, filters, previewing, bottom, focus) = {
            let ws_ref = ws_entity.read(cx);
            (
                ws_ref.tabs[ws_ref.active].right.is_some(),
                ws_ref.per_pane,
                ws_ref.show_filters,
                ws_ref.preview.is_some(),
                ws_ref.preview_bottom,
                ws_ref.pane().read(cx).focus_handle(),
            )
        };
        let pane = ws_entity.read(cx).pane().clone();
        let overflow = overflow.to_vec();
        Button::new("cb-more").ghost().small().icon(Lucide::Ellipsis).named_tooltip(tr("Ещё")).dropdown_menu_with_anchor(
            Anchor::TopLeft,
            move |menu, window, cx| {
                let ui = General::get(cx).ui;
                let item = |label: &'static str, icon: Lucide, f: WorkspaceFn| {
                    let ws = ws.clone();
                    PopupMenuItem::new(label).icon(icon).on_click(move |_, window, cx| {
                        let _ = ws.update(cx, |this, cx| f(this, window, cx));
                    })
                };
                let mut menu = menu.action_context(focus.clone()).min_w(crate::ui::s(270.));
                if !overflow.is_empty() {
                    let view_mode = pane.read(cx).view_mode();
                    for action in &overflow {
                        match action {
                            BarAction::Rename => {
                                let p = pane.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(tr("Переименовать"))
                                        .icon(Lucide::Pencil)
                                        .on_click(move |_, window, cx| {
                                            p.update(cx, |p, cx| {
                                                p.focus(window, cx);
                                                p.on_rename(&pane::Rename, window, cx);
                                            });
                                        }),
                                );
                            }
                            BarAction::Share => {
                                let p = pane.clone();
                                let focus_share = focus.clone();
                                let (localsend, shelf) = (ui.feat_localsend, ui.feat_shelf);
                                menu = menu.submenu_with_icon(
                                    Some(Lucide::Share2.into()),
                                    tr("Поделиться"),
                                    window,
                                    cx,
                                    move |sub, _, cx| {
                                        share_menu_items(sub, p.clone(), localsend, shelf, focus_share.clone(), cx)
                                    },
                                );
                            }
                            BarAction::Sort => {
                                let p = pane.clone();
                                menu = menu.submenu_with_icon(
                                    Some(Lucide::ArrowUpDown.into()),
                                    tr("Сортировка"),
                                    window,
                                    cx,
                                    move |sub, window, cx| sort_menu_items(sub, p.clone(), window, cx),
                                );
                            }
                            BarAction::View => {
                                let p = pane.clone();
                                let ws_view = ws.clone();
                                menu = menu.submenu_with_icon(
                                    Some(view_icon(view_mode).into()),
                                    tr("Вид"),
                                    window,
                                    cx,
                                    move |sub, _, cx| view_menu_items(sub, p.clone(), ws_view.clone(), cx),
                                );
                            }
                            BarAction::RestoreAll => {
                                let p = pane.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(tr("Восстановить всё"))
                                        .icon(Lucide::RotateCcw)
                                        .on_click(move |_, window, cx| {
                                            p.update(cx, |p, cx| {
                                                p.focus(window, cx);
                                                p.trash_restore(true, window, cx);
                                            });
                                        }),
                                );
                            }
                            BarAction::EmptyTrash => {
                                let p = pane.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(tr("Очистить корзину"))
                                        .icon(Lucide::PackageOpen)
                                        .on_click(move |_, window, cx| {
                                            p.update(cx, |p, cx| {
                                                p.focus(window, cx);
                                                p.trash_empty(window, cx);
                                            });
                                        }),
                                );
                            }
                            _ => {}
                        }
                    }
                    menu = menu.separator();
                }
                menu = menu
                    .menu_with_icon(tr("Отменить"), Lucide::Undo2, Box::new(Undo))
                    .menu_with_icon(tr("Повторить"), Lucide::Redo2, Box::new(Redo))
                    .menu_with_icon(tr("Выделить всё"), Lucide::SquareCheck, Box::new(pane::SelectAll))
                    .menu_with_icon(tr("Инвертировать выделение"), Lucide::ArrowLeftRight, Box::new(pane::InvertSelection))
                    .menu_with_icon(tr("Выделить с тем же расширением"), Lucide::Files, Box::new(pane::SelectSameExt))
                    .separator()
                    .item(
                        item(tr("Фильтры и группы"), Lucide::SlidersHorizontal, |this, _, cx| {
                            this.show_filters = !this.show_filters;
                            cx.notify();
                        })
                        .checked(filters),
                    );
                if dual {
                    menu = menu
                        .menu_with_icon(tr("Поменять панели местами"), Lucide::ArrowLeftRight, Box::new(SwapPanes))
                        .menu_with_icon(tr("Открыть эту папку в другой панели"), Lucide::Columns2, Box::new(SyncOtherPane))
                        .item(item(tr("Сравнить панели"), Lucide::ArrowLeftRight, |this, w, cx| {
                            this.on_compare(&ComparePanes, w, cx)
                        }))
                        .item(
                            item(tr("Свои вкладки у каждой панели"), Lucide::Columns2, |this, w, cx| {
                                let on = !this.per_pane;
                                this.set_per_pane(on, w, cx);
                            })
                            .checked(per_pane),
                        );
                }
                if previewing {
                    menu = menu.item(
                        item(tr("Предпросмотр снизу"), Lucide::Eye, |this, _, cx| {
                            this.preview_bottom = !this.preview_bottom;
                            this.schedule_save(cx);
                            cx.notify();
                        })
                        .checked(bottom),
                    );
                }
                if ui.feat_terminal {
                    menu = menu.menu_with_icon(tr("Терминал здесь"), Lucide::Terminal, Box::new(OpenTerminal));
                }
                menu.separator()
                    .menu_with_icon(tr("Палитра команд"), Lucide::Command, Box::new(OpenPalette))
                    .menu_with_icon(tr("Свойства"), Lucide::Info, Box::new(pane::ShowProperties))
            },
        )
    }
}

impl Render for CommandBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(ws_entity) = self.ws.upgrade() else {
            return div().into_any_element();
        };
        self.render_command_bar(&ws_entity, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    /// Fixed Russian labels keep width assertions independent of the UI language.
    fn russian_groups() -> Vec<CommandBarGroup> {
        let item = |label: &'static str, primary: bool, caret: bool| CommandBarItem { label, primary, caret };
        vec![
            CommandBarGroup {
                separator_after: true,
                items: vec![item("Создать", true, true)],
            },
            CommandBarGroup {
                separator_after: true,
                items: vec![
                    item("Вырезать", true, false),
                    item("Копировать", true, false),
                    item("Вставить", true, false),
                    item("Переименовать", false, false),
                    item("Поделиться", false, true),
                    item("Удалить", true, false),
                ],
            },
            CommandBarGroup {
                separator_after: true,
                items: vec![item("Сортировка", false, true), item("Вид", false, true)],
            },
        ]
    }

    fn planner_groups(trash: bool) -> Vec<CommandBarGroup> {
        commandbar_groups(trash)
            .into_iter()
            .map(|group| CommandBarGroup {
                separator_after: group.separator_after,
                items: group
                    .items
                    .into_iter()
                    .map(|item| CommandBarItem { label: item.label, primary: item.primary, caret: item.caret })
                    .collect(),
            })
            .collect()
    }

    fn hidden_count(plan: &CommandBarPlan) -> usize {
        plan.groups.iter().flat_map(|group| group.hidden.iter()).filter(|hidden| **hidden).count()
    }

    fn label_count(plan: &CommandBarPlan) -> usize {
        plan.groups.iter().flat_map(|group| group.labels.iter()).filter(|show| **show).count()
    }

    #[test]
    fn adaptive_layout_goes_full_primary_icons_then_compact() {
        let groups = russian_groups();
        let toolbar = 200.;
        let full = compute_commandbar_layout(1600., &groups, toolbar, true);
        assert_eq!(full.mode, CommandBarMode::Full);
        assert_eq!(full.groups.len(), 3);
        assert_eq!(hidden_count(&full), 0);
        assert_eq!(label_count(&full), 9);

        let medium = compute_commandbar_layout(1050., &groups, toolbar, true);
        assert_eq!(medium.mode, CommandBarMode::PrimaryLabels);
        assert_eq!(hidden_count(&medium), 0);
        // Primary labels stay; secondary actions (Rename, Share, Sort, View) are icons.
        assert_eq!(label_count(&medium), 5);

        let narrow = compute_commandbar_layout(750., &groups, toolbar, true);
        assert_eq!(narrow.mode, CommandBarMode::Icons);
        assert_eq!(hidden_count(&narrow), 0);
        assert_eq!(label_count(&narrow), 0);

        let tight = compute_commandbar_layout(320., &groups, toolbar, true);
        assert_eq!(tight.mode, CommandBarMode::Compact);
        assert_eq!(label_count(&tight), 0);
        assert_eq!(hidden_count(&tight), 4);
        assert!(tight.width < narrow.width);
        assert!(narrow.width < medium.width);
        assert!(medium.width < full.width);
        // All secondary actions can be moved into the overflow menu.
        let overflow: Vec<BarAction> = tight
            .groups
            .iter()
            .zip(commandbar_groups(false).iter())
            .flat_map(|(plan, group)| {
                plan.hidden
                    .iter()
                    .zip(group.items.iter())
                    .filter_map(|(hidden, item)| (*hidden).then_some(item.action))
            })
            .collect();
        assert_eq!(overflow, vec![BarAction::Rename, BarAction::Share, BarAction::Sort, BarAction::View]);
    }

    #[test]
    fn layout_boundaries_trigger_at_measured_width() {
        let groups = russian_groups();
        let toolbar = 180.;
        let full = compute_commandbar_layout(10_000., &groups, toolbar, true);
        assert_eq!(full.mode, CommandBarMode::Full);
        let just_below = compute_commandbar_layout(full.width - 1., &groups, toolbar, true);
        assert_eq!(just_below.mode, CommandBarMode::PrimaryLabels);
        let just_below_primary = compute_commandbar_layout(just_below.width - 1., &groups, toolbar, true);
        assert_eq!(just_below_primary.mode, CommandBarMode::Icons);
        let just_below_icons = compute_commandbar_layout(just_below_primary.width - 1., &groups, toolbar, true);
        assert_eq!(just_below_icons.mode, CommandBarMode::Compact);
        // Not finite falls back to the compact layout instead of panicking.
        assert_eq!(compute_commandbar_layout(f32::NAN, &groups, toolbar, true).mode, CommandBarMode::Compact);
    }

    #[test]
    fn long_russian_labels_and_scaled_ui_need_more_room() {
        let short = vec![CommandBarGroup {
            separator_after: true,
            items: vec![
                CommandBarItem { label: "Вид", primary: true, caret: false },
                CommandBarItem { label: "Ещё", primary: false, caret: false },
            ],
        }];
        let long = vec![CommandBarGroup {
            separator_after: true,
            items: vec![
                CommandBarItem { label: "Вид", primary: true, caret: false },
                CommandBarItem {
                    label: "Очень длинное название вторичной команды",
                    primary: false,
                    caret: false,
                },
            ],
        }];
        let short_full = compute_commandbar_layout(10_000., &short, 0., true);
        let long_full = compute_commandbar_layout(10_000., &long, 0., true);
        assert_eq!(short_full.mode, CommandBarMode::Full);
        assert!(long_full.width > short_full.width + 100.);
        let avail = short_full.width + 1.;
        assert_eq!(compute_commandbar_layout(avail, &short, 0., true).mode, CommandBarMode::Full);
        assert_eq!(compute_commandbar_layout(avail, &long, 0., true).mode, CommandBarMode::PrimaryLabels);
        // At 150% UI scaling the design budget shrinks by 1.5x.
        let scaled = compute_commandbar_layout(short_full.width / 1.5, &short, 0., true);
        assert_ne!(scaled.mode, CommandBarMode::Full);
    }

    #[test]
    fn trash_layout_reserves_overflow_button_when_compact() {
        let groups = planner_groups(true);
        let wide = compute_commandbar_layout(1200., &groups, 0., true);
        assert_eq!(wide.mode, CommandBarMode::Full);
        assert_eq!(hidden_count(&wide), 0);
        let tight = compute_commandbar_layout(80., &groups, 0., true);
        assert_eq!(tight.mode, CommandBarMode::Compact);
        // RestoreAll, EmptyTrash, Sort, and View overflow into `cb-more`.
        assert_eq!(hidden_count(&tight), 4);
        assert_eq!(label_count(&tight), 0);
    }
}
