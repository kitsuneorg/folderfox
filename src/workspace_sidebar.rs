//! Workspace home dashboard, sidebar, folder tree, and filter bar renderers.

use super::*;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _};

#[path = "sidebar_pins.rs"]
mod sidebar_pins;

/// Drag payload for reordering pinned folders inside the sidebar.
struct DraggedPin(PathBuf);

#[cfg(not(target_os = "macos"))]
static TRASH_REFRESH_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(not(target_os = "macos"))]
struct TrashRefreshGuard;

#[cfg(not(target_os = "macos"))]
impl Drop for TrashRefreshGuard {
    fn drop(&mut self) {
        TRASH_REFRESH_ACTIVE.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Starts at most one background timer task to refresh the Recycle Bin badge
/// off the `render()` hot path, notifying windows only when the state flips.
#[cfg(not(target_os = "macos"))]
fn ensure_trash_refresh_loop(cx: &mut Context<Workspace>) {
    if TRASH_REFRESH_ACTIVE
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        )
        .is_err()
    {
        return;
    }
    cx.spawn(async move |this, cx| {
        let _guard = TrashRefreshGuard;
        let mut last = crate::trash::cached_non_empty();
        loop {
            let active = cx.update(|cx| cx.active_window().is_some());
            if active {
                crate::trash::refresh_non_empty_async();
            }
            cx.background_executor()
                .timer(std::time::Duration::from_secs(5))
                .await;
            let now = crate::trash::cached_non_empty();
            let alive = this
                .update(cx, |_, cx| {
                    if now != last {
                        last = now;
                        cx.refresh_windows();
                    }
                })
                .is_ok();
            if !alive {
                break;
            }
        }
    })
    .detach();
}

/// Opens Finder's Trash folder on macOS.
#[cfg(target_os = "macos")]
fn open_macos_trash(window: &mut Window, cx: &mut App) {
    let Some(trash_dir) = dirs::home_dir().map(|h| h.join(".Trash")) else {
        window.push_notification(tr("Не удалось открыть"), cx);
        return;
    };
    if let Err(e) = crate::macos::open(&["-a", "Finder"], &[trash_dir]) {
        window.push_notification(trf("Не удалось открыть: {}", &[&crate::i18n::say(&e)]), cx);
    }
}

/// True for a visible mounted volume directly under `/Volumes` on macOS.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn is_macos_volume(path: &Path) -> bool {
    path.parent() == Some(Path::new("/Volumes"))
        && path
            .file_name()
            .is_some_and(|name| !name.as_encoded_bytes().starts_with(b"."))
}

/// Maps an accent name (Russian or English) to its hex color.
fn workspace_color_name(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    if let Some((_, hex)) = crate::settings::ACCENTS.iter().find(|(n, _)| n.to_lowercase() == lower) {
        return Some(hex);
    }
    const ALIASES: &[(&str, &str)] = &[
        ("terracotta", "e5714a"),
        ("orange", "e5714a"),
        ("blue", "3b82f6"),
        ("purple", "8b5cf6"),
        ("pink", "ec4899"),
        ("red", "ef4444"),
        ("green", "22c55e"),
        ("teal", "14b8a6"),
        ("cyan", "14b8a6"),
    ];
    ALIASES.iter().find(|(n, _)| *n == lower).map(|(_, hex)| *hex)
}

/// Accent color of a saved workspace: explicit hex/name, else a stable color
/// derived from its name.
fn workspace_accent(ws: &NamedWorkspace, fallback: Hsla) -> Hsla {
    if let Some(spec) = ws.color.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(hex) = workspace_color_name(spec) {
            if let Some(c) = crate::themes::parse(hex) {
                return c;
            }
        }
        let hex = spec.trim_start_matches('#');
        let valid = hex.bytes().all(|b| b.is_ascii_hexdigit());
        if (hex.len() == 6 && valid) || (hex.len() == 3 && valid) {
            let expanded: String = if hex.len() == 3 {
                hex.chars().flat_map(|c| [c, c]).collect()
            } else {
                hex.to_string()
            };
            if let Some(c) = crate::themes::parse(&expanded) {
                return c;
            }
        }
    }
    let mut h: u64 = 0xcbf29ce484222325;
    for b in ws.name.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    let (_, hex) = crate::settings::ACCENTS[(h as usize) % crate::settings::ACCENTS.len()];
    crate::themes::parse(hex).unwrap_or(fallback)
}

/// Readable ink on an accent-colored button.
fn ink_on(accent: Hsla) -> Hsla {
    let c = Rgba::from(accent);
    let lum = 0.299 * c.r + 0.587 * c.g + 0.114 * c.b;
    if lum > 0.55 {
        gpui_kit::hsla(0., 0., 0.12, 1.)
    } else {
        gpui_kit::hsla(0., 0., 0.98, 1.)
    }
}

/// Dialog to put a pinned folder into an existing or a new group.
fn open_pin_group_dialog(path: PathBuf, window: &mut Window, cx: &mut App) {
    let groups = session::pin_groups();
    let current = groups
        .iter()
        .find(|g| g.paths.iter().any(|p| crate::util::path_eq(p, &path)))
        .map(|g| g.name.clone());
    let input = cx.new(|cx| {
        let s = InputState::new(window, cx).placeholder(tr("Название группы"));
        s.focus(window, cx);
        s
    });
    let path_display = path.to_string_lossy().into_owned();
    let path_remove = path.clone();
    let has_current = current.is_some();
    let _ = window.open_centered(cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let mut body = v_flex().gap_2().w_full();
        body = body.child(div().text_xs().text_color(muted).child(trf("Путь: {}", &[&path_display])));
        if !groups.is_empty() {
            body = body.child(div().text_xs().text_color(muted).child(tr("Существующие группы")));
            let mut chips = h_flex().gap_1().flex_wrap();
            for (i, group) in groups.iter().enumerate() {
                let gname = group.name.clone();
                let p = path.clone();
                let active = current.as_deref() == Some(group.name.as_str());
                chips = chips.child(
                    Button::new(("pin-group-pick", i))
                        .small()
                        .when(active, |b| b.primary())
                        .label(group.name.clone())
                        .on_click(move |_, window, cx| {
                            let _ = session::set_pin_group(&p, &gname);
                            cx.refresh_windows();
                            window.close_dialog(cx);
                        }),
                );
            }
            body = body.child(chips);
        }
        body = body.child(div().text_xs().text_color(muted).child(tr("Новая группа")));
        let p_create = path.clone();
        let in_create = input.clone();
        let p_enter = path.clone();
        let in_enter = input.clone();
        body = body.child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                            if ev.keystroke.key == "enter" {
                                let name = in_enter.read(cx).value().trim().to_string();
                                if !name.is_empty() {
                                    let _ = session::set_pin_group(&p_enter, &name);
                                    cx.refresh_windows();
                                    window.close_dialog(cx);
                                }
                                cx.stop_propagation();
                            }
                        })
                        .child(Input::new(&input)),
                )
                .child(
                    Button::new("pin-group-create")
                        .small()
                        .primary()
                        .label(tr("В группу"))
                        .on_click(move |_, window, cx| {
                            let name = in_create.read(cx).value().trim().to_string();
                            if name.is_empty() {
                                return;
                            }
                            let _ = session::set_pin_group(&p_create, &name);
                            cx.refresh_windows();
                            window.close_dialog(cx);
                        }),
                ),
        );
        let p_remove = path_remove.clone();
        dialog
            .title(tr("Группа пина"))
            .w(crate::ui::s(400.))
            .child(body)
            .footer(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(if has_current {
                        Button::new("pin-group-remove")
                            .small()
                            .ghost()
                            .label(tr("Убрать из группы"))
                            .on_click(move |_, window, cx| {
                                let _ = session::remove_pin_from_group(&p_remove);
                                cx.refresh_windows();
                                window.close_dialog(cx);
                            })
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(
                        Button::new("pin-group-cancel")
                            .small()
                            .label(tr("Отмена"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    });
}

impl Workspace {
    /// Context menu of a drive in the sidebar: display alias or hide the drive.
    fn open_drive_menu(
        &mut self,
        path: PathBuf,
        default_label: String,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let alias_path = path.clone();
            let alias_def = default_label.clone();
            let hide_path = path.clone();
            menu.min_w(crate::ui::s(220.))
                .item(
                    PopupMenuItem::new(tr("Псевдоним отображения")).on_click(
                        move |_, window, cx| {
                            crate::place_names::open_rename_dialog(
                                alias_path.clone(),
                                alias_def.clone(),
                                window,
                                cx,
                            );
                        },
                    ),
                )
                .item(
                    PopupMenuItem::new(tr("Скрыть из боковой панели"))
                        .icon(Lucide::EyeOff)
                        .on_click(move |_, _, cx| {
                            let mut g = crate::settings::General::get(cx);
                            g.ui.toggle_hidden_drive(&hide_path);
                            crate::settings::set_general(g, cx);
                        }),
                )
        });
        let sub = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.drive_menu = None;
            this.focus_active(window, cx);
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.tab_menu = None;
        self.history_menu = None;
        self.drive_menu = Some(DriveMenu { menu, pos: at, _sub: sub });
        cx.notify();
    }

    pub(super) fn render_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        self.render_sidebar_as(false, window, cx)
    }

    /// `compact`: the same layout with every text made invisible (headings,
    /// hints) and no tool dock, so a narrow clip of it shows only the icons at
    /// exactly the places the full panel has them; hovering then widens the
    /// clip and the labels appear around icons that stay put. Always the
    /// places view (tree rows would be clipped away).
    pub(super) fn render_sidebar_as(&self, compact: bool, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        prof_scope!("sidebar render");
        let _part = crate::perf::part("sidebar");
        let current = self.pane().read(cx).path.clone();
        let hover_mode = crate::settings::General::get(cx).ui.sidebar_hover;
        let theme = cx.theme();
        let mono = theme.mono_font_family.clone();
        let (accent, muted, border, primary, danger, drop_bg, sidebar_bg) = (
            theme.accent,
            theme.muted_foreground,
            theme.border,
            theme.primary,
            theme.danger,
            theme.drag_border,
            crate::glass::panel(cx),
        );

        let fluent = crate::ui::fluent();
        let fg = theme.foreground;
        let heading = |text: &'static str| {
            div()
                .px_2()
                .pt_5()
                .pb_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if compact { transparent_black() } else { muted })
                // NavigationView headers: BodyStrong in the text colour.
                .when(fluent, |d| {
                    d.px(crate::ui::s(16.)).pt_4().pb_2().text_sm().when(!compact, |d| d.text_color(fg))
                })
                .whitespace_nowrap()
                .overflow_hidden()
                .child(text)
        };
        // A clickable sidebar row that also accepts dropped files and
        // spring-opens after ~600 ms of hovering a drag over it.
        let item = |id: ElementId, path: PathBuf, cx: &mut Context<Self>| {
            let (nav, drop_in, drop_ext) = (path.clone(), path.clone(), path.clone());
            let (spring1, spring2, leave1, leave2) =
                (path.clone(), path.clone(), path.clone(), path.clone());
            let active = path == current;
            v_flex()
                .id(id)
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .hover(move |s| s.bg(accent))
                .when(active, move |s| s.bg(accent).when(!fluent, |s| s.font_weight(FontWeight::MEDIUM)))
                .map(crate::design::fluent_ui::nav_item)
                .map(|d| crate::design::fluent_ui::nav_selected(d, active, cx))
                .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(drop_bg))
                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                    let inside = ev.bounds.contains(&ev.event.position);
                    let mods = window.modifiers();
                    let paths = ev.drag(cx).paths.clone();
                    pane::update_drag_hint(&paths, &spring1, inside, mods.shift, mods.control, cx);
                    if inside {
                        if !paths.iter().any(|p| crate::util::path_eq(p, &spring1)) {
                            this.arm_spring_side(spring1.clone(), window, cx);
                        }
                    } else if this.spring_side.as_ref() == Some(&leave1) {
                        this.clear_spring();
                    }
                }))
                .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                    if ev.bounds.contains(&ev.event.position) {
                        this.arm_spring_side(spring2.clone(), window, cx);
                    } else if this.spring_side.as_ref() == Some(&leave2) {
                        this.clear_spring();
                    }
                }))
                .on_drop(cx.listener(move |this, d: &DraggedFiles, window, cx| {
                    this.clear_spring();
                    pane::clear_drag_hint(cx);
                    pane::drop_files(d.paths.to_vec(), drop_in.clone(), window, cx)
                }))
                .on_drop(cx.listener(move |this, d: &ExternalPaths, window, cx| {
                    this.clear_spring();
                    pane::drop_files(d.paths().to_vec(), drop_ext.clone(), window, cx)
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.navigate(nav.clone(), window, cx)
                }))
        };

        let tree_mode = self.sidebar_tree && !compact;
        // Reserve both icons, two tool buttons, padding and gaps. Measure the
        // translated labels in the selected font before switching to icons.
        let label_width = |text| crate::ui::text_width(window, text, &theme.font_family, 12., FontWeight::SEMIBOLD);
        let icon_switch = compact
            || self.sidebar_w < 120. + label_width(tr("Места").into()) + label_width(tr("Дерево").into());
        let ui_dock = crate::settings::General::get(cx).ui;
        #[cfg(not(target_os = "macos"))]
        if ui_dock.feat_recycle {
            ensure_trash_refresh_loop(cx);
        }
        let switch: AnyElement = {
            h_flex()
                .h(crate::ui::s(32.))
                .px_1()
                .gap_1()
                .items_center()
                .flex_shrink_0()
                .overflow_hidden()
                .border_b_1()
                .border_color(border.opacity(0.6))
                .child(
                    div()
                        .id("sidebar-places")
                        .role(Role::Tab)
                        .aria_label(tr("Места"))
                        .aria_selected(!tree_mode)
                        .h_full()
                        .px_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .font_weight(if !tree_mode { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                        .text_color(if !tree_mode { fg } else { muted })
                        .border_b_2()
                        .border_color(if !tree_mode { primary } else { transparent_black() })
                        .cursor_pointer()
                        .hover(move |s| s.text_color(fg))
                        .child(Icon::new(Lucide::House).size_3p5())
                        .when(!icon_switch, |d| d.child(tr("Места")))
                        .when(icon_switch, |d| d.tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(tr("Места")).build(window, cx)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar_tree = false;
                            this.schedule_save(cx);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("sidebar-tree")
                        .role(Role::Tab)
                        .aria_label(tr("Дерево"))
                        .aria_selected(tree_mode)
                        .h_full()
                        .px_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .font_weight(if tree_mode { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                        .text_color(if tree_mode { fg } else { muted })
                        .border_b_2()
                        .border_color(if tree_mode { primary } else { transparent_black() })
                        .cursor_pointer()
                        .hover(move |s| s.text_color(fg))
                        .child(Icon::new(Lucide::FolderTree).size_3p5())
                        .when(!icon_switch, |d| d.child(tr("Дерево")))
                        .when(icon_switch, |d| d.tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(tr("Дерево")).build(window, cx)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar_tree = true;
                            this.schedule_save(cx);
                            cx.notify();
                        })),
                )
                .child(div().flex_1())
                .child(
                    Button::new("sidebar-workspaces")
                        .xsmall()
                        .ghost()
                        .icon(Lucide::LayoutGrid)
                        .named_tooltip(trf(
                            "Рабочие пространства  {}",
                            &[&keymap::shortcut("OpenWorkspaces", cx)],
                        ))
                        .on_click(cx.listener(|_, _, window, cx| {
                            window.dispatch_action(Box::new(OpenWorkspaces), cx);
                        })),
                )
                .child(
                    Button::new("sidebar-collapse-rail")
                        .xsmall()
                        .ghost()
                        .map(|b| match (hover_mode, self.rail_collapsed) {
                            // Slid out over the files: pin it in place.
                            (true, true) => b.icon(Lucide::Pin).named_tooltip(tr("Закрепить панель (Alt+Shift+R)")),
                            (true, false) => b.icon(Lucide::PinOff).named_tooltip(tr("Открепить панель (Alt+Shift+R)")),
                            _ => b.icon(Icon::new(IconName::PanelLeftClose)).named_tooltip(tr("Свернуть в Rail (Alt+Shift+R)")),
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.rail_collapsed = !this.rail_collapsed;
                            this.sidebar_peek = false;
                            this.peek_over = [false; 2];
                            this.schedule_save(cx);
                            cx.notify();
                        })),
                )
                .into_any_element()
        };

        // Compact single-row tool dock at the bottom of the sidebar (fits 170 px):
        // primary tools + "Инструменты" overflow menu + Recycle Bin on the right.
        // Downloads stays in the main toolbar and the overflow menu, so the dock
        // does not repeat it while both are visible.
        let shelf_card = (ui_dock.show_sidebar_tools && ui_dock.feat_shelf)
            .then(|| self.render_shelf_card(compact, cx));
        let dl_offered = crate::downloads_ui::offered(cx);
        let tools_dock = (ui_dock.show_sidebar_tools && !compact).then(|| {
            let ws_menu = cx.entity().downgrade();
            let ui_m = ui_dock.clone();
            let tools = h_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .items_center()
                .when(ui_dock.feat_disk_usage, |d| {
                    d.child(
                        Button::new("sb-dock-disk")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::ChartPie)
                            .named_tooltip(trf("Анализ диска  {}", &[&keymap::shortcut("OpenDiskUsage", cx)]))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_open_disk_usage(&OpenDiskUsage, window, cx);
                            })),
                    )
                })
                .when(ui_dock.feat_git, |d| {
                    d.child(
                        Button::new("sb-dock-git")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::GitBranch)
                            .named_tooltip(trf("Git-репозиторий  {}", &[&keymap::shortcut("OpenGitPanel", cx)]))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_open_git(&OpenGitPanel, window, cx);
                            })),
                    )
                })
                .when(ui_dock.feat_terminal, |d| {
                    d.child(
                        Button::new("sb-dock-terminal")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::Terminal)
                            .named_tooltip(trf("Терминал здесь  {}", &[&keymap::shortcut("OpenTerminal", cx)]))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_open_terminal(&OpenTerminal, window, cx);
                            })),
                    )
                })
                .child(
                    Button::new("sb-dock-tools")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::Wrench)
                            .named_tooltip(tr("Инструменты"))
                            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                                menu = menu.min_w(crate::ui::s(230.));
                                if crate::plugins::search_plugin_id().is_some() {
                                    let ws = ws_menu.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(tr("Умный поиск…"))
                                            .icon(Lucide::ScanEye)
                                            .on_click(move |_, window, cx| {
                                                let _ = ws.update(cx, |this, cx| {
                                                    this.on_open_semantic_search(&OpenSemanticSearch, window, cx)
                                                });
                                            }),
                                    );
                                }
                                if dl_offered {
                                    let ws = ws_menu.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(tr("Загрузки"))
                                            .icon(Lucide::Download)
                                            .on_click(move |_, window, cx| {
                                                let _ = ws.update(cx, |this, cx| this.on_open_downloads(&OpenDownloads, window, cx));
                                            }),
                                    );
                                }
                                if ui_m.feat_clouds {
                                    let ws = ws_menu.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(tr("Облака и FTP"))
                                            .icon(Lucide::Cloud)
                                            .on_click(move |_, window, cx| {
                                                let _ = ws.update(cx, |this, cx| this.on_open_clouds(&OpenCloudManager, window, cx));
                                            }),
                                    );
                                }
                                if ui_m.feat_organizer {
                                    let ws = ws_menu.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(tr("Автоорганизатор"))
                                            .icon(Lucide::SlidersHorizontal)
                                            .on_click(move |_, window, cx| {
                                                let _ = ws.update(cx, |this, cx| this.on_open_organizer(&OpenOrganizer, window, cx));
                                            }),
                                    );
                                }
                                if ui_m.feat_dupes {
                                    let ws = ws_menu.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(tr("Найти дубликаты…"))
                                            .icon(Lucide::Files)
                                            .on_click(move |_, window, cx| {
                                                let _ = ws.update(cx, |this, cx| this.on_find_duplicates(&FindDuplicates, window, cx));
                                            }),
                                    );
                                }
                                {
                                    let ws = ws_menu.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(tr("Быстрое сравнение папок"))
                                            .icon(Lucide::Columns2)
                                            .on_click(move |_, window, cx| {
                                                let _ = ws.update(cx, |this, cx| {
                                                    let t = &this.tabs[this.active];
                                                    let left = t.left.read(cx).path.clone();
                                                    let right = t.right.as_ref().map(|r| r.read(cx).path.clone()).unwrap_or_else(|| left.clone());
                                                    crate::compare_ui::open(left, right, window, cx);
                                                });
                                            }),
                                    );
                                }
                                if ui_m.feat_localsend {
                                    let ws = ws_menu.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(tr("LocalSend (LAN)"))
                                            .icon(Lucide::Send)
                                            .on_click(move |_, window, cx| {
                                                let _ = ws.update(cx, |this, cx| this.on_open_localsend(&OpenLocalSend, window, cx));
                                            }),
                                    );
                                }
                                menu
                            }),
                );
            h_flex()
                .id("sidebar-tools-dock")
                .h(crate::ui::s(32.))
                .px_1()
                .gap_0p5()
                .flex_shrink_0()
                .items_center()
                .border_t_1()
                .border_color(border.opacity(0.6))
                .child(tools)
                .when(ui_dock.feat_recycle, |d| {
                    let non_empty = crate::trash::cached_non_empty();
                    let ws_open = cx.weak_entity();
                    let recycle = Button::new("sb-dock-recycle")
                        .ghost()
                        .xsmall()
                        .icon(Lucide::Trash)
                        .named_tooltip(trf("Корзина  {}", &[&keymap::shortcut("OpenRecycleBin", cx)]))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.navigate(PathBuf::from(crate::trash::URI), window, cx);
                        }))
                        .context_menu(move |mut menu, _, _| {
                            let open_ws = ws_open.clone();
                            menu = menu.min_w(crate::ui::s(200.)).item(
                                PopupMenuItem::new(tr("Открыть корзину"))
                                    .icon(Lucide::Folder)
                                    .on_click(move |_, window, cx| {
                                        let _ = open_ws.update(cx, |this, cx| {
                                            this.navigate(PathBuf::from(crate::trash::URI), window, cx)
                                        });
                                    }),
                            );
                            menu = menu.item(
                                PopupMenuItem::new(tr("Очистить корзину"))
                                    .icon(Lucide::Trash)
                                    .on_click(move |_, window, cx| {
                                        crate::pane::confirm_empty_trash(None, None, window, cx);
                                    }),
                            );
                            #[cfg(target_os = "macos")]
                            {
                                menu = menu.separator().item(
                                    PopupMenuItem::new(tr("Открыть в Finder"))
                                        .icon(Lucide::ExternalLink)
                                        .on_click(move |_, window, cx| {
                                            open_macos_trash(window, cx);
                                        }),
                                );
                            }
                            menu
                        });
                    d.child(
                        div()
                            .relative()
                            .flex()
                            .items_center()
                            .child(recycle)
                            .when(non_empty, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .top(crate::ui::s(3.))
                                        .right(crate::ui::s(3.))
                                        .size(crate::ui::s(6.))
                                        .rounded_full()
                                        .bg(danger)
                                        .border_1()
                                        .border_color(sidebar_bg),
                                )
                            }),
                    )
                })
        });

        let vertical_tabs_section = (crate::settings::General::get(cx).ui.tab_style == "vertical"
            && !self.per_pane)
            .then(|| self.render_vertical_tabs_section(compact, cx));
        if tree_mode {
            let tags_section = self.tag_section(compact, cx);
            let workspaces_strip = self.render_workspaces_strip(cx);
            return v_flex()
                .w(crate::ui::s(self.sidebar_w))
                .h_full()
                .flex_shrink_0()
                .bg(sidebar_bg)
                .border_r_1()
                .border_color(border.opacity(0.6))
                .text_sm()
                .child(switch)
                .when_some(vertical_tabs_section, |d, tabs| d.child(tabs))
                .child(self.render_tree(&current, cx))
                .when_some(tags_section, |d, tags| d.child(div().px_1().child(tags)))
                .children(shelf_card)
                .children(tools_dock)
                .when_some(workspaces_strip, |d, strip| d.child(strip))
                .into_any_element();
        }
        // Rows must not shrink inside the scroll area (that clipped the drive lines).
        let mut list = v_flex()
            .flex_shrink_0()
            .p_1()
            .gap_0p5()
            // NavigationViewItemButtonMargin: 4 px between items.
            .when(fluent, |d| d.gap(crate::ui::s(4.)))
            .child(heading(tr("Быстрый доступ")));
        for (i, place) in self.places.iter().enumerate() {
            let is_cur = place.path == current;
            let icon: AnyElement = {
                Icon::new(place.icon)
                    .size_4()
                    .text_color(if is_cur { primary } else { muted })
                    .into_any_element()
            };
            let def_label = place.label.to_string();
            let shown = crate::place_names::display_or(&place.path, def_label.clone(), cx);
            let (alias_p, alias_def) = (place.path.clone(), def_label);
            let allow_alias = !crate::location::Location::parse(&place.path).is_home();
            list = list.child(
                item(("place", i).into(), place.path.clone(), cx)
                    .when(allow_alias, |d| {
                        d.on_mouse_down(MouseButton::Right, move |_, window, cx| {
                            cx.stop_propagation();
                            crate::place_names::open_rename_dialog(alias_p.clone(), alias_def.clone(), window, cx);
                        })
                    })
                    .child(h_flex().gap_2().items_center().child(icon).child(div().truncate().child(shown))),
            );
        }

        // Pinned folders: drop folders on the heading to pin them.
        list = list.child(
            div()
                .id("pins-heading")
                .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(drop_bg))
                .on_drop(cx.listener(|_this, d: &DraggedFiles, _, cx| {
                    let paths = d.paths.clone();
                    cx.spawn(async move |this, cx| {
                        let dirs: Vec<PathBuf> = cx
                            .background_executor()
                            .spawn(async move { paths.iter().filter(|p| p.is_dir()).cloned().collect() })
                            .await;
                        let _ = this.update(cx, |ws, cx| {
                            for p in dirs {
                                ws.pin(p, cx);
                            }
                        });
                    })
                    .detach();
                }))
                .child(heading(tr("Закреплённые"))),
        );
        if self.pins.is_empty() {
            list = list.child(
                div()
                    .px_2()
                    .pb_1()
                    .text_xs()
                    .text_color(if compact { transparent_black() } else { muted })
                    .child(tr("Ctrl+D или перетащите папку сюда")),
            );
        }
        let pin_groups = session::pin_groups();
        let (ungrouped, grouped) = sidebar_pins::partition(&self.pins, &pin_groups);
        let render_pin_row = |this: &Self,
                              i: usize,
                              pin: PathBuf,
                              in_group: bool,
                              cx: &mut Context<Self>|
         -> AnyElement {
            let is_cur = pin == current;
            let icon: AnyElement = {
                Icon::new(Lucide::Pin)
                    .size_3p5()
                    .text_color(if is_cur { primary } else { muted })
                    .into_any_element()
            };
            let target = pin.clone();
            let unpin_target = pin.clone();
            let drag_path = pin.clone();
            let drop_pin = pin.clone();
            let def_name = fs::display_name(&pin);
            let shown = crate::place_names::display_or(&pin, def_name.clone(), cx);
            let drag_label = shown.clone();
            let (alias_p, alias_def) = (pin.clone(), def_name);
            let (alias_p_btn, alias_def_btn) = (alias_p.clone(), alias_def.clone());
            let pin_group: SharedString = format!("pin-row-{i}").into();
            let hop_hint = this.hop_hint_for(&HopTarget::Pin(pin.clone()));
            let menu_ws = cx.weak_entity();
            item(("pin", i).into(), pin, cx)
                .group(pin_group.clone())
                .on_drag(DraggedPin(drag_path), move |_, _, _, cx| {
                    let label = drag_label.clone();
                    let preview = pane::DragPreview::new(
                        SharedString::from(label),
                        false,
                        pane::DragVisual::Icon(Lucide::Pin),
                        cx,
                    );
                    cx.new(move |_| preview)
                })
                .drag_over::<DraggedPin>(move |s, _, _, _| s.border_t_2().border_color(drop_bg))
                .on_drop(cx.listener(move |this, dragged: &DraggedPin, _, cx| {
                    cx.stop_propagation();
                    if sidebar_pins::reorder(&mut this.pins, &dragged.0, &drop_pin) {
                        this.schedule_save(cx);
                        cx.notify();
                    }
                }))
                .context_menu(move |menu, _, _| {
                    let mut menu = menu.min_w(crate::ui::s(220.));
                    let a_path = alias_p.clone();
                    let a_def = alias_def.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr("Псевдоним отображения"))
                            .icon(Lucide::Pencil)
                            .on_click(move |_, window, cx| {
                                crate::place_names::open_rename_dialog(
                                    a_path.clone(),
                                    a_def.clone(),
                                    window,
                                    cx,
                                );
                            }),
                    );
                    let add_path = target.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr("Добавить в группу…"))
                            .icon(Lucide::FolderPlus)
                            .on_click(move |_, window, cx| {
                                open_pin_group_dialog(add_path.clone(), window, cx);
                            }),
                    );
                    if in_group {
                        let remove_path = target.clone();
                        menu = menu.item(PopupMenuItem::new(tr("Убрать из группы")).on_click(
                            move |_, _, cx| {
                                let _ = session::remove_pin_from_group(&remove_path);
                                cx.refresh_windows();
                            },
                        ));
                    }
                    let unpin_ws = menu_ws.clone();
                    let unpin_path = target.clone();
                    menu.separator().item(PopupMenuItem::new(tr("Открепить")).on_click(
                        move |_, _, cx| {
                            let path = unpin_path.clone();
                            let _ = unpin_ws.update(cx, |this, cx| {
                                let _ = session::remove_pin_from_group(&path);
                                this.unpin(&path, cx);
                            });
                        },
                    ))
                })
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(icon)
                        .child(div().flex_1().min_w_0().truncate().child(shown))
                        .when_some(hop_hint, |d, code| d.child(hop_badge(&code, cx)))
                        .child(
                            // Scroll can change the hovered row between prepaint and paint.
                            // Keep both buttons in the layout throughout the frame.
                            h_flex()
                                .flex_shrink_0()
                                .invisible()
                                .group_hover(pin_group, |s| s.visible())
                                .items_center()
                                .child(
                                    Button::new(("rename-pin", i))
                                        .ghost()
                                        .xsmall()
                                        .icon(Lucide::Pencil)
                                        .named_tooltip(tr("Псевдоним отображения"))
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            crate::place_names::open_rename_dialog(
                                                alias_p_btn.clone(),
                                                alias_def_btn.clone(),
                                                window,
                                                cx,
                                            );
                                        }),
                                )
                                .child(
                                    Button::new(("unpin", i))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Close)
                                        .named_tooltip(tr("Открепить"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let _ = session::remove_pin_from_group(&unpin_target);
                                            this.unpin(&unpin_target, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element()
        };
        let mut pin_row_idx = 0usize;
        for pin in ungrouped {
            let i = pin_row_idx;
            pin_row_idx += 1;
            list = list.child(render_pin_row(self, i, pin, false, cx));
        }
        for (gi, (group, members)) in pin_groups.iter().zip(grouped).enumerate() {
            if members.is_empty() {
                continue;
            }
            let collapsed = group.collapsed;
            let group_name = group.name.clone();
            let toggle_name = group.name.clone();
            let count = members.len();
            list = list.child(
                h_flex()
                    .id(("pin-group", gi))
                    .role(Role::Button)
                    .aria_label(group_name.clone())
                    .px_2()
                    .py_1()
                    .gap_1()
                    .rounded_md()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(accent))
                    .map(crate::design::fluent_ui::nav_line)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let _ = session::toggle_pin_group_collapsed(&toggle_name);
                        cx.notify();
                    }))
                    .child(
                        Icon::new(if collapsed { Lucide::ChevronRight } else { Lucide::ChevronDown })
                            .size_3()
                            .text_color(muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(group_name),
                    )
                    .child(div().flex_shrink_0().text_xs().text_color(muted).child(count.to_string())),
            );
            if !collapsed {
                for pin in members {
                    let i = pin_row_idx;
                    pin_row_idx += 1;
                    list = list.child(render_pin_row(self, i, pin, true, cx));
                }
            }
        }

        // Colored tags: click sets the active pane's `tag:<id>` filter.
        if let Some(tags_section) = self.tag_section(compact, cx) {
            list = list.child(tags_section);
        }

        // Cloud sync roots (OneDrive, Google Drive, Nextcloud Desktop, Dropbox...) + connected Cloud/FTP profiles + VFS plugins
        let cloud_profiles = crate::cloud_store::load_profiles_light().profiles;
        let plugin_vfs = crate::cloud_vfs::plugin_vfs_accounts();
        if !self.sync_roots.is_empty() || !cloud_profiles.is_empty() || !plugin_vfs.is_empty() {
            list = list.child(heading(tr("Облака и сеть")));
            for (i, acc) in plugin_vfs.into_iter().enumerate() {
                let id_open = acc.id.clone();
                list = list.child(
                    h_flex()
                        .id(("sb-plugin-vfs", i))
                        .px_2()
                        .py_1()
                        .gap_2()
                        .rounded_md()
                        .items_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(accent))
                        .map(crate::design::fluent_ui::nav_line)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let root = crate::cloud_vfs::root_of(&id_open);
                            this.pane().update(cx, |p, cx| p.navigate(root, window, cx));
                        }))
                        .child(Icon::new(Lucide::Plug).size_4().text_color(muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("{} ({})", acc.name, tr("Плагин"))),
                        ),
                );
            }
            for (i, prof) in cloud_profiles.into_iter().enumerate() {
                let id_open = prof.id.clone();
                let (id_del, name_del) = (prof.id.clone(), prof.name.clone());
                list = list.child(
                    h_flex()
                        .id(("sb-cloud-prof", i))
                        .px_2()
                        .py_1()
                        .gap_2()
                        .rounded_md()
                        .items_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(accent))
                        .map(crate::design::fluent_ui::nav_line)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let root = crate::cloud_vfs::root_of(&id_open);
                            this.pane().update(cx, |p, cx| p.navigate(root, window, cx));
                        }))
                        .child(Icon::new(Lucide::Cloud).size_4().text_color(muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("{} ({})", prof.name, prof.kind.label())),
                        )
                        .child(
                            Button::new(("sb-cloud-del", i))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .named_tooltip(tr("Отключить"))
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    cx.stop_propagation();
                                    crate::cloud_ui::remove_asking(id_del.clone(), &name_del, window, cx);
                                })),
                        ),
                );
            }
            for (i, (label, path)) in self.sync_roots.iter().enumerate() {
                let icon = icons::icon(IconKey::Path(path.clone()), IconName::Globe, muted, cx);
                let shown = crate::place_names::display_or(path, label.clone(), cx);
                let (alias_p, alias_def) = (path.clone(), label.clone());
                list = list.child(
                    item(("sync-root", i).into(), path.clone(), cx)
                        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                            cx.stop_propagation();
                            crate::place_names::open_rename_dialog(alias_p.clone(), alias_def.clone(), window, cx);
                        })
                        .child(h_flex().gap_2().child(icon).child(div().truncate().child(shown))),
                );
            }
        }
        // WSL distributions: opening one boots it, so no shell icon lookups here.
        if crate::settings::General::get(cx).ui.feat_wsl && !self.wsl.is_empty() {
            list = list.child(heading(tr("Linux (WSL)")));
            for (i, name) in self.wsl.iter().enumerate() {
                let root = crate::wsl::root_of(name);
                list = list.child(
                    item(("wsl", i).into(), root, cx).child(
                        h_flex()
                            .gap_2()
                            .child(Icon::new(Lucide::Terminal).size_4().text_color(muted))
                            .child(div().truncate().child(name.clone())),
                    ),
                );
            }
        }
        let sections: [(&str, &[fs::DriveKind], IconName); 3] = [
            (tr("Диски"), &[fs::DriveKind::Fixed, fs::DriveKind::Removable], IconName::HardDrive),
            (tr("Устройства"), &[fs::DriveKind::Device], IconName::Cpu),
            (tr("Сеть"), &[fs::DriveKind::Network], IconName::Network),
        ];
        let mut n = 0usize;
        let hidden_drives = crate::settings::General::get(cx).ui;
        for (title, kinds, fallback) in sections {
            let drives: Vec<&fs::DriveInfo> = self
                .drives
                .iter()
                .filter(|d| kinds.contains(&d.kind) && !hidden_drives.is_drive_hidden(&d.path))
                .collect();
            let recent: Vec<PathBuf> = if title == tr("Сеть") {
                self.recent_net.iter().filter(|p| !self.drives.iter().any(|d| &d.path == *p)).cloned().collect()
            } else {
                Vec::new()
            };
            let network = title == tr("Сеть") && cfg!(target_os = "linux");
            if drives.is_empty() && recent.is_empty() && !network {
                continue;
            }
            list = list.child(heading(title));
            if network {
                // GVfs: browse the network, connect to a server by address.
                list = list.child(
                    item("network-browse".into(), PathBuf::from("network:///"), cx).child(
                        h_flex()
                            .gap_2()
                            .child(Icon::new(IconName::Globe).size_4().text_color(muted))
                            .child(div().truncate().child(tr("Обзор сети"))),
                    ),
                );
                list = list.child(
                    h_flex()
                        .id("network-connect")
                        .px_2()
                        .py_1()
                        .gap_2()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(move |s| s.bg(accent))
                        .map(crate::design::fluent_ui::nav_line)
                        .child(Icon::new(IconName::Plus).size_4().text_color(muted))
                        .child(div().truncate().child(tr("Подключиться к серверу…")))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let pane = this.pane().clone();
                            crate::connect::ask_server(pane, window, cx);
                        })),
                );
            }
            for drive in drives {
                n += 1;
                let icon_name = if drive.kind == fs::DriveKind::Removable {
                    IconName::MemoryStick
                } else {
                    fallback.clone()
                };
                let is_cur_drive = drive.path == current;
                let icon: AnyElement = {
                    Icon::new(icon_name)
                        .size_4()
                        .text_color(if is_cur_drive { primary } else { muted })
                        .into_any_element()
                };
                let eject = (fs::is_gvfs_mount(&drive.path) || crate::sshfs::is_ours(&drive.path)).then(|| {
                    let target = drive.path.clone();
                    Button::new(("eject", n))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .named_tooltip(tr("Отключить"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            let target = target.clone();
                            cx.spawn_in(window, async move |this, cx| {
                                let t = target.clone();
                                let result = cx.background_spawn(async move { crate::gvfs::unmount(&t) }).await;
                                let _ = this.update_in(cx, |this, window, cx| {
                                    match result {
                                        Ok(()) => this.drives.retain(|d| d.path != target),
                                        Err(e) => window.push_notification(trf("Не удалось отключить: {}", &[&crate::i18n::say(&e)]), cx),
                                    }
                                    cx.notify();
                                });
                            })
                            .detach();
                            let _ = this;
                        }))
                });
                // USB sticks and other removable drives known to udisks, plus
                // mounted `/Volumes/*` entries on macOS (ejected via `fs::eject_device`).
                let mac_volume = cfg!(target_os = "macos") && is_macos_volume(&drive.path);
                let unplug = ((drive.kind == fs::DriveKind::Removable && drive.device.is_some()) || mac_volume).then(|| {
                    let d = drive.clone();
                    Button::new(("unplug", n))
                        .ghost()
                        .xsmall()
                        .icon(IconName::ArrowUp)
                        .named_tooltip(tr("Извлечь"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            if d.device.is_some() {
                                this.eject_removable(d.clone(), window, cx);
                                return;
                            }
                            let mut moved = false;
                            for pane in this.all_panes() {
                                if pane.read(cx).path.starts_with(&d.path) {
                                    moved = true;
                                    pane.update(cx, |p, cx| p.navigate(PathBuf::from(fs::HOME), window, cx));
                                }
                            }
                            let target = d.path.to_string_lossy().into_owned();
                            let disk = d.disk.clone();
                            cx.spawn_in(window, async move |this, cx| {
                                let result = cx
                                    .background_spawn(async move { fs::eject_device(&target, disk.as_deref()) })
                                    .await;
                                let _ = this.update_in(cx, |this, window, cx| {
                                    match result {
                                        Ok(true) => window.push_notification(tr("Можно извлечь"), cx),
                                        Ok(false) => {
                                            window.push_notification(tr("Отключено, но питание не снято"), cx)
                                        }
                                        Err(e) => {
                                            let mut msg =
                                                trf("Не удалось извлечь: {}", &[&crate::i18n::say(&e)]);
                                            if moved {
                                                msg.push_str(&format!(
                                                    " ({})",
                                                    tr("панели переведены на главную")
                                                ));
                                            }
                                            window.push_notification(msg, cx)
                                        }
                                    }
                                    this.reload_drives(cx);
                                });
                            })
                            .detach();
                        }))
                });
                let def_title = drive.title();
                let shown_title = crate::place_names::display_or(&drive.path, def_title.clone(), cx);
                let (alias_p, alias_def) = (drive.path.clone(), def_title);
                let free_compact = drive.space.map(|(free, _)| fs::format_size(free));
                let mut row = item(("drive", n).into(), drive.path.clone(), cx)
                    .gap_1()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                            this.open_drive_menu(
                                alias_p.clone(),
                                alias_def.clone(),
                                ev.position,
                                window,
                                cx,
                            );
                        }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(icon)
                            .child(div().flex_1().min_w_0().truncate().child(shown_title))
                            .when_some(free_compact, |d, f| {
                                d.child(
                                    div()
                                        .font_family(mono.clone())
                                        .text_xs()
                                        .text_color(muted)
                                        .flex_shrink_0()
                                        .child(f),
                                )
                            })
                            .children(eject)
                            .children(unplug),
                    );
                if let Some((free, total)) = drive.space {
                    let used = if total > 0 {
                        (1.0 - free as f32 / total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let bar = if used > 0.92 { danger } else { primary };
                    row = row.child(
                        div()
                            .h(crate::ui::s(2.))
                            .w_full()
                            .rounded_full()
                            .bg(border)
                            .child(div().h_full().rounded_full().bg(bar).w(relative(used))),
                    );
                }
                list = list.child(row);
            }
            // Plugged-in but unmounted sticks: a click mounts and opens them.
            if title == tr("Диски") {
                for (i, drive) in self.idle_drives.iter().enumerate() {
                    if hidden_drives.is_drive_hidden(&drive.path) {
                        continue;
                    }
                    let dev = drive.device.clone().unwrap_or_default();
                    list = list.child(
                        h_flex()
                            .id(("idle-drive", i))
                            .px_2()
                            .py_1()
                            .gap_2()
                            .rounded_md()
                            .cursor_pointer()
                            .hover(move |s| s.bg(accent))
                            .map(crate::design::fluent_ui::nav_line)
                            .child(Icon::new(IconName::MemoryStick).size_4().text_color(muted))
                            .child(div().flex_1().min_w_0().truncate().child(drive.title()))
                            .child(div().text_xs().text_color(muted).child(tr("не подключён")))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let pane = this.pane().clone();
                                this.mount_idle(dev.clone(), pane, window, cx);
                            })),
                    );
                }
            }
            // Shares opened by path (\\server\share) recently.
            for share in recent {
                n += 1;
                let def_label = share.to_string_lossy().into_owned();
                let shown = crate::place_names::display_or(&share, def_label.clone(), cx);
                let (alias_p, alias_def) = (share.clone(), def_label);
                list = list.child(
                    item(("share", n).into(), share, cx)
                        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                            cx.stop_propagation();
                            crate::place_names::open_rename_dialog(alias_p.clone(), alias_def.clone(), window, cx);
                        })
                        .child(
                            h_flex()
                                .gap_2()
                                .child(Icon::new(IconName::Network).size_4().text_color(muted))
                                .child(div().truncate().child(shown)),
                        ),
                );
            }
        }
        v_flex()
            .w(crate::ui::s(self.sidebar_w))
            .h_full()
            .flex_shrink_0()
            .bg(sidebar_bg)
            .border_r_1()
            .border_color(border.opacity(0.6))
            .text_sm()
            .when(!compact, |d| d.track_focus(&self.sidebar_focus))
            .child(switch)
            .when_some(vertical_tabs_section, |d, tabs| d.child(tabs))
            .child(div().id("sidebar").flex_1().min_h_0().overflow_y_scroll().child(list.pb_2()))
            .when_some(shelf_card, |d, card| {
                d.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .border_t_1()
                        .border_color(border.opacity(0.6))
                        .pt_1()
                        .child(card),
                )
            })
            .children(tools_dock)
            .when_some((!compact).then(|| self.render_workspaces_strip(cx)).flatten(), |d, strip| {
                d.child(strip)
            })
            .into_any_element()
    }
}

impl Workspace {
}

#[path = "workspace_home.rs"]
mod home;
#[path = "workspace_sidebar_tree.rs"]
mod side_tree;
#[path = "workspace_vtabs.rs"]
mod vtabs;
