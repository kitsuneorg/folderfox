//! Workspace home dashboard, sidebar, folder tree, and filter bar renderers.

use super::*;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _};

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

/// Hostname for the Home screen header (cached once; falls back to "Этот компьютер").
fn home_title() -> SharedString {
    static HOST: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let host = HOST.get_or_init(|| {
        std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .ok()
            .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    });
    match host {
        Some(h) => SharedString::from(h.clone()),
        None => SharedString::from(tr("Этот компьютер")),
    }
}

impl Workspace {
    pub(super) fn render_home(&self, pane: &Entity<FilePane>, cx: &mut Context<Self>) -> AnyElement {
        self.render_home_canvas(pane, cx).into_any_element()
    }

    fn render_home_canvas(&self, pane: &Entity<FilePane>, cx: &mut Context<Self>) -> impl IntoElement {
        prof_scope!("home render");
        let theme = cx.theme();
        let (border, muted, fg, primary, danger, accent, surface) = (
            theme.border,
            theme.muted_foreground,
            theme.foreground,
            theme.primary,
            theme.danger,
            theme.accent,
            crate::glass::panel(cx),
        );
        let ui = crate::settings::General::get(cx).ui;
        let section_hdr = |title: &'static str| {
            div()
                .pb_1p5()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .child(title)
        };
        let open = |pane: &Entity<FilePane>, path: PathBuf| {
            let pane = pane.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                pane.update(cx, |p, cx| p.navigate(path.clone(), window, cx));
            }
        };
        let tag = (pane.entity_id().as_u64() & 0xFFFF) as usize * 10_000;

        // Compact architectural storage table (hairline-divided rows, no chunky Explorer cards)
        let mut storage_rows = v_flex()
            .w_full()
            .rounded_md()
            .bg(surface.opacity(0.65))
            .border_1()
            .border_color(border)
            .overflow_hidden();
        let total_drives = self.drives.len() + self.idle_drives.len();
        for (i, drive) in self.drives.iter().enumerate() {
            let icon_name = if drive.kind == fs::DriveKind::Removable {
                IconName::MemoryStick
            } else {
                IconName::HardDrive
            };
            let def_title = drive.title();
            let shown_title = crate::place_names::display_or(&drive.path, def_title.clone(), cx);
            let (alias_p, alias_def) = (drive.path.clone(), def_title);
            let mut row = h_flex()
                .id(("home-drive", tag + i))
                .role(Role::Button)
                .aria_label(shown_title.clone())
                .w_full()
                .px_3()
                .py_2()
                .gap_3()
                .items_center()
                .when(i > 0, |d| d.border_t_1().border_color(border))
                .cursor_pointer()
                .hover(move |d| d.bg(accent))
                .on_click(open(pane, drive.path.clone()))
                .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                    cx.stop_propagation();
                    crate::place_names::open_rename_dialog(alias_p.clone(), alias_def.clone(), window, cx);
                })
                .child(Icon::new(icon_name).size_4().text_color(muted))
                .child(
                    div()
                        .w(crate::ui::s(190.))
                        .flex_shrink_0()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(shown_title),
                );
            if let Some((free, total)) = drive.space {
                let used = if total > 0 {
                    (1.0 - free as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                row = row
                    .child(
                        div().flex_1().min_w(crate::ui::s(80.)).h(crate::ui::s(3.)).rounded_full().bg(border).child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(if used > 0.92 { danger } else { primary })
                                .w(relative(used)),
                        ),
                    )
                    .child(
                        div()
                            .w(crate::ui::s(176.))
                            .flex_shrink_0()
                            .text_right()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{} / {}", fs::format_size(free), fs::format_size(total))),
                    );
            } else {
                row = row.child(div().flex_1());
            }
            if drive.kind == fs::DriveKind::Removable && drive.device.is_some() {
                let target = drive.clone();
                row = row.child(
                    Button::new(("home-eject", tag + i))
                        .ghost()
                        .xsmall()
                        .icon(IconName::ArrowUp)
                        .named_tooltip(tr("Извлечь"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.eject_removable(target.clone(), window, cx);
                        })),
                );
            }
            storage_rows = storage_rows.child(row);
        }
        for (i, drive) in self.idle_drives.iter().enumerate() {
            let dev = drive.device.clone().unwrap_or_default();
            let target = pane.clone();
            let idx = self.drives.len() + i;
            storage_rows = storage_rows.child(
                h_flex()
                    .id(("home-idle", tag + i))
                    .role(Role::Button)
                    .aria_label(drive.title())
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .when(idx > 0, |d| d.border_t_1().border_color(border))
                    .cursor_pointer()
                    .hover(move |d| d.bg(accent))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.mount_idle(dev.clone(), target.clone(), window, cx);
                    }))
                    .child(Icon::new(IconName::MemoryStick).size_4().text_color(muted))
                    .child(div().flex_1().min_w_0().truncate().text_sm().text_color(fg).child(drive.title()))
                    .child(div().text_xs().text_color(muted).child(tr("не подключён"))),
            );
        }

        // Left column: Places + Pins + Clouds (calm monochrome flat rows)
        let mut left_col = v_flex().flex_1().min_w(crate::ui::s(280.)).gap_4();
        let mut left_any = false;
        if ui.home_quick_access {
            let mut places_list = v_flex().gap_0p5();
            for (i, place) in self.places.iter().enumerate().filter(|(_, p)| !crate::location::Location::parse(&p.path).is_home()) {
                let shown = crate::place_names::display_or(&place.path, place.label.to_string(), cx);
                places_list = places_list.child(
                    h_flex()
                        .id(("home-place", tag + i))
                        .role(Role::Button)
                        .aria_label(shown.clone())
                        .px_2p5()
                        .py_1p5()
                        .gap_2p5()
                        .items_center()
                        .rounded_sm()
                        .cursor_pointer()
                        .hover(move |d| d.bg(accent))
                        .on_click(open(pane, place.path.clone()))
                        .child(Icon::new(place.icon).size_4().text_color(muted))
                        .child(div().flex_1().min_w_0().truncate().text_sm().text_color(fg).child(shown)),
                );
            }
            left_col = left_col.child(v_flex().child(section_hdr(tr("Быстрый доступ"))).child(places_list));
            left_any = true;
        }

        if ui.home_pinned {
            let mut pins_list = v_flex().gap_0p5();
            if self.pins.is_empty() {
                pins_list = pins_list.child(
                    div().px_2p5().py_1().text_xs().text_color(muted).child(tr("Нет закреплённых папок — нажмите Ctrl+D")),
                );
            } else {
                for (i, pin) in self.pins.iter().enumerate() {
                    let shown = crate::place_names::display_or(pin, fs::display_name(pin), cx);
                    pins_list = pins_list.child(
                        h_flex()
                            .id(("home-pin", tag + i))
                            .role(Role::Button)
                            .aria_label(shown.clone())
                            .px_2p5()
                            .py_1p5()
                            .gap_2p5()
                            .items_center()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(move |d| d.bg(accent))
                            .on_click(open(pane, pin.clone()))
                            .child(Icon::new(Lucide::Pin).size_3p5().text_color(primary))
                            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(fg).child(shown)),
                    );
                }
            }
            left_col = left_col.child(v_flex().child(section_hdr(tr("Закреплённые"))).child(pins_list));
            left_any = true;
        }

        if ui.home_clouds {
            let cloud_profiles = crate::cloud_ui::load_profiles_light().profiles;
            let plugin_vfs = crate::cloud_vfs::plugin_vfs_accounts();
            if !cloud_profiles.is_empty() || !plugin_vfs.is_empty() || !self.sync_roots.is_empty() {
                let mut cloud_list = v_flex().gap_0p5();
                for (i, acc) in plugin_vfs.into_iter().enumerate() {
                    let id_open = acc.id.clone();
                    cloud_list = cloud_list.child(
                        h_flex()
                            .id(("home-plugin-vfs", tag + i))
                            .role(Role::Button)
                            .aria_label(acc.name.clone())
                            .px_2p5()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(move |d| d.bg(accent))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let root = crate::cloud_vfs::root_of(&id_open);
                                this.pane().update(cx, |p, cx| p.navigate(root, window, cx));
                            }))
                            .child(Icon::new(Lucide::Plug).size_4().text_color(muted))
                            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(fg).child(acc.name))
                            .child(div().text_xs().text_color(muted).child(tr("Плагин"))),
                    );
                }
                for (i, prof) in cloud_profiles.into_iter().enumerate() {
                    let id_open = prof.id.clone();
                    let (id_del, name_del) = (prof.id.clone(), prof.name.clone());
                    let kind_lbl = prof.kind.label();
                    cloud_list = cloud_list.child(
                        h_flex()
                            .id(("home-cloud", tag + i))
                            .role(Role::Button)
                            .aria_label(prof.name.clone())
                            .px_2p5()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(move |d| d.bg(accent))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let root = crate::cloud_vfs::root_of(&id_open);
                                this.pane().update(cx, |p, cx| p.navigate(root, window, cx));
                            }))
                            .child(Icon::new(Lucide::Cloud).size_4().text_color(muted))
                            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(fg).child(prof.name))
                            .child(div().text_xs().text_color(muted).child(kind_lbl))
                            .child(
                                Button::new(("home-cloud-del", tag + i))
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
                    cloud_list = cloud_list.child(
                        h_flex()
                            .id(("home-sync", tag + i))
                            .role(Role::Button)
                            .aria_label(label.clone())
                            .px_2p5()
                            .py_1p5()
                            .gap_2p5()
                            .items_center()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(move |d| d.bg(accent))
                            .on_click(open(pane, path.clone()))
                            .child(Icon::new(IconName::Globe).size_4().text_color(muted))
                            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(fg).child(label.clone())),
                    );
                }
                left_col = left_col.child(v_flex().child(section_hdr(tr("Облака и сеть"))).child(cloud_list));
                left_any = true;
            }
        }

        // Right column: Recent folders (tabular, clean path hierarchy)
        let mut right_any = false;
        let mut right_col = v_flex().flex_1().min_w(crate::ui::s(320.));
        if ui.home_recent {
            let mut recent_list = v_flex().gap_0p5();
            let recents: Vec<&PathBuf> = self
                .recent
                .iter()
                .filter(|p| crate::location::Location::parse(p).caps().has(crate::location::LocationCaps::CAN_RECENT))
                .take(14)
                .collect();
            if recents.is_empty() {
                recent_list = recent_list.child(div().px_2p5().py_1().text_xs().text_color(muted).child(tr("Нет недавних папок")));
            } else {
                for (i, dir) in recents.into_iter().enumerate() {
                    let parent = dir
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let name = fs::display_name(dir);
                    recent_list = recent_list.child(
                        h_flex()
                            .id(("home-recent", tag + i))
                            .role(Role::Button)
                            .aria_label(name.clone())
                            .px_2p5()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(move |d| d.bg(accent))
                            .on_click(open(pane, dir.clone()))
                            .child(Icon::new(IconName::Folder).size_4().text_color(muted))
                            .child(div().w(crate::ui::s(170.)).flex_shrink_0().truncate().text_sm().text_color(fg).child(name))
                            .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted).child(parent)),
                    );
                }
            }
            right_col = right_col.child(section_hdr(tr("Недавние папки"))).child(recent_list);
            right_any = true;
        }
        let mut columns = h_flex().w_full().items_start().gap_6().flex_wrap();
        if left_any {
            columns = columns.child(left_col);
        }
        if right_any {
            columns = columns.child(right_col);
        }
        let all_home_sections_hidden = !ui.home_quick_access
            && !ui.home_pinned
            && !ui.home_clouds
            && !ui.home_recent
            && !ui.home_storage;

        let focus = pane.read(cx).focus_handle();
        let content = v_flex()
            .w_full()
            .max_w(crate::ui::s(940.))
            .gap_6()
            // Architectural Header + Instant Search / Command Launch Strip
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .flex_wrap()
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(crate::ui::s(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(fg)
                                    .child(home_title()),
                            )
                            .child(div().text_xs().text_color(muted).child(trf("Дисков: {}", &[&total_drives]))),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                h_flex()
                                    .id("home-quick-search")
                                    .role(Role::Button)
                                    .aria_label(search_hint(cx))
                                    .h(crate::ui::s(32.))
                                    .px_3()
                                    .gap_2()
                                    .items_center()
                                    .rounded_md()
                                    .bg(surface)
                                    .border_1()
                                    .border_color(border)
                                    .text_xs()
                                    .text_color(muted)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(accent).text_color(fg))
                                    .child(Icon::new(Lucide::Search).size_3p5().text_color(muted))
                                    .child(search_hint(cx))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.on_focus_search(&FocusSearch, window, cx);
                                    })),
                            )
                            .child(
                                h_flex()
                                    .id("home-quick-palette")
                                    .role(Role::Button)
                                    .aria_label(tr("Палитра команд"))
                                    .h(crate::ui::s(32.))
                                    .px_3()
                                    .gap_2()
                                    .items_center()
                                    .rounded_md()
                                    .bg(surface)
                                    .border_1()
                                    .border_color(border)
                                    .text_xs()
                                    .text_color(muted)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(accent).text_color(fg))
                                    .child(Icon::new(Lucide::Command).size_3p5())
                                    .child(tr("Палитра команд"))
                                    .child(crate::ui::kbd(keymap::shortcut("OpenPalette", cx), cx))
                                    .on_click(cx.listener(|_, _, window, cx| {
                                        window.dispatch_action(Box::new(OpenPalette), cx);
                                    })),
                            ),
                    ),
            )
            // Storage Table Strip
            .when(ui.home_storage, |d| {
                d.child(v_flex().w_full().child(section_hdr(tr("Хранилище"))).child(storage_rows))
            })
            // Two-column Navigation & Recents split
            .when(left_any || right_any, |d| d.child(columns))
            .when(all_home_sections_hidden, |d| {
                d.child(
                    div()
                        .w_full()
                        .py_6()
                        .text_center()
                        .text_sm()
                        .text_color(muted)
                        .child(tr("Все разделы скрыты в настройках")),
                )
            })
            // Subtle bottom utility strip (monochrome, understated)
            .child(
                h_flex()
                    .w_full()
                    .pt_3()
                    .border_t_1()
                    .border_color(border.opacity(0.6))
                    .gap_2()
                    .flex_wrap()
                    .when(ui.feat_disk_usage, |d| {
                        d.child(
                            Button::new("home-act-disk")
                                .ghost()
                                .small()
                                .icon(Lucide::ChartPie)
                                .label(tr("Анализ диска"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.on_open_disk_usage(&OpenDiskUsage, window, cx);
                                })),
                        )
                    })
                    .when(ui.feat_git, |d| {
                        d.child(
                            Button::new("home-act-git")
                                .ghost()
                                .small()
                                .icon(Lucide::GitBranch)
                                .label(tr("Git-репозиторий"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.on_open_git(&OpenGitPanel, window, cx);
                                })),
                        )
                    })
                    .when(ui.feat_clouds, |d| {
                        d.child(
                            Button::new("home-act-clouds")
                                .ghost()
                                .small()
                                .icon(Lucide::Cloud)
                                .label(tr("Облака и FTP"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.on_open_clouds(&OpenCloudManager, window, cx);
                                })),
                        )
                    })
                    .when(ui.feat_shelf, |d| {
                        d.child(
                            Button::new("home-act-shelf")
                                .ghost()
                                .small()
                                .icon(Lucide::Layers)
                                .label(tr("Полка"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.on_open_shelf(&OpenShelf, window, cx);
                                })),
                        )
                    })
                    .when(ui.feat_localsend, |d| {
                        d.child(
                            Button::new("home-act-localsend")
                                .ghost()
                                .small()
                                .icon(Lucide::Send)
                                .label(tr("LocalSend (LAN)"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.on_open_localsend(&OpenLocalSend, window, cx);
                                })),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("home-act-settings")
                            .ghost()
                            .small()
                            .icon(IconName::Settings)
                            .label(tr("Настройки"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_open_settings(&OpenSettings, window, cx);
                            })),
                    ),
            );

        v_flex()
            .id(("home-page", tag))
            .key_context("FilePane")
            .size_full()
            .items_center()
            .px_8()
            .py_6()
            .overflow_y_scroll()
            .track_focus(&focus)
            .child(content)
    }

    /// Kind chips, size and date bands and grouping for the active pane.
    pub(super) fn render_filter_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::pane::{DateBand, Group, SizeBand};
        let pane = self.pane().clone();
        let (spec, group) = {
            let p = pane.read(cx);
            (p.filter_spec().clone(), p.group())
        };
        let border = cx.theme().border;
        let chip = |id: (&'static str, usize), label: &'static str, on: bool| {
            Button::new(id).xsmall().label(label).selected(on).when(!on, |b| b.ghost())
        };
        let mut kinds = h_flex().gap_1().flex_wrap();
        for (i, kind) in fs::Category::ALL.into_iter().enumerate() {
            let pane = pane.clone();
            kinds = kinds.child(chip(("kind", i), kind.label(), spec.kinds.contains(&kind)).on_click(
                move |_, _, cx| {
                    pane.update(cx, |p, cx| {
                        p.update_view(cx, |s, _| {
                            if !s.kinds.remove(&kind) {
                                s.kinds.insert(kind);
                            }
                        })
                    })
                },
            ));
        }
        let mut sizes = h_flex().gap_1();
        for (i, band) in SizeBand::ALL.into_iter().enumerate() {
            let pane = pane.clone();
            sizes = sizes.child(chip(("size", i), band.label(), spec.size == band).on_click(move |_, _, cx| {
                pane.update(cx, |p, cx| p.update_view(cx, |s, _| s.size = band))
            }));
        }
        let mut dates = h_flex().gap_1();
        for (i, band) in DateBand::ALL.into_iter().enumerate() {
            let pane = pane.clone();
            dates = dates.child(chip(("date", i), band.label(), spec.date == band).on_click(move |_, _, cx| {
                pane.update(cx, |p, cx| p.update_view(cx, |s, _| s.date = band))
            }));
        }
        let mut groups = h_flex().gap_1();
        for (i, g) in Group::ALL.into_iter().enumerate() {
            let pane = pane.clone();
            groups = groups.child(chip(("group", i), g.label(), group == g).on_click(move |_, _, cx| {
                pane.update(cx, |p, cx| p.update_view(cx, |_, gr| *gr = g))
            }));
        }
        let reset = {
            let pane = pane;
            Button::new("filters-reset").xsmall().ghost().label(tr("Сбросить")).on_click(move |_, _, cx| {
                pane.update(cx, |p, cx| {
                    p.update_view(cx, |s, g| {
                        *s = Default::default();
                        *g = Group::None;
                    })
                })
            })
        };
        v_flex()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border)
            .child(kinds)
            .child(h_flex().gap_3().flex_wrap().child(sizes).child(dates).child(groups).child(reset))
    }

    /// The folder tree, opened down to the current folder.
    pub(super) fn render_tree(&self, current: &Path, cx: &mut Context<Self>) -> impl IntoElement {
        let roots: Vec<PathBuf> = if cfg!(windows) {
            self.drives.iter().filter(|d| d.kind != fs::DriveKind::Device).map(|d| d.path.clone()).collect()
        } else {
            let mut roots: Vec<PathBuf> = dirs::home_dir().into_iter().collect();
            roots.extend(self.drives.iter().filter(|d| d.kind != fs::DriveKind::Device).map(|d| d.path.clone()));
            roots
        };
        let rows = self.tree.rows(&roots, current);
        let missing: Vec<PathBuf> = self.tree.missing(&rows);
        if !missing.is_empty() {
            // Load the children of opened folders in the background.
            let entity = cx.entity().downgrade();
            cx.defer(move |cx| {
                let Some(this) = entity.upgrade() else { return };
                this.update(cx, |this, cx| this.load_tree(missing, cx));
            });
        }
        let theme = cx.theme();
        let (accent, muted, drop_bg, fg) = (theme.accent, theme.muted_foreground, theme.drag_border, theme.foreground);
        let entity = cx.entity();
        let current = current.to_path_buf();
        uniform_list("folder-tree", rows.len(), move |range, _, cx| {
            range
                .map(|i| {
                    let row = &rows[i];
                    let (path, toggle_path, drop_in, drop_ext) =
                        (row.path.clone(), row.path.clone(), row.path.clone(), row.path.clone());
                    let (nav_ws, toggle_ws) = (entity.clone(), entity.clone());
                    let (drop_ws1, drop_ws2) = (entity.clone(), entity.clone());
                    let (spring_ws1, spring_ws2) = (entity.clone(), entity.clone());
                    let (spring1_path, spring2_path, clear1_path, clear2_path) =
                        (row.path.clone(), row.path.clone(), row.path.clone(), row.path.clone());
                    let icon = icons::icon(IconKey::Path(row.path.clone()), IconName::Folder, muted, cx);
                    let selected = row.path == current;
                    let open = row.open;
                    h_flex()
                        .id(("tree-row", i))
                        .h(crate::ui::s(24.))
                        .pl(crate::ui::s(4. + row.depth as f32 * 14.))
                        .pr_1()
                        .gap_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_color(fg)
                        .hover(move |s| s.bg(accent))
                        .when(selected, move |s| s.bg(accent))
                        .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(drop_bg))
                        .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                        .on_drag_move(move |ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                            let inside = ev.bounds.contains(&ev.event.position);
                            let mods = window.modifiers();
                            let paths = ev.drag(cx).paths.clone();
                            pane::update_drag_hint(&paths, &spring1_path, inside, mods.shift, mods.control, cx);
                            let ws = spring_ws1.clone();
                            ws.update(cx, |this, cx| {
                                if inside {
                                    if !paths.iter().any(|p| crate::util::path_eq(p, &spring1_path)) {
                                        this.arm_spring_tree(spring1_path.clone(), open, window, cx);
                                    }
                                } else if this.spring_tree.as_ref() == Some(&clear1_path) {
                                    this.clear_spring();
                                }
                            });
                        })
                        .on_drag_move(move |ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                            let ws = spring_ws2.clone();
                            ws.update(cx, |this, cx| {
                                if ev.bounds.contains(&ev.event.position) {
                                    this.arm_spring_tree(spring2_path.clone(), open, window, cx);
                                } else if this.spring_tree.as_ref() == Some(&clear2_path) {
                                    this.clear_spring();
                                }
                            });
                        })
                        .on_drop(move |d: &DraggedFiles, window, cx| {
                            pane::clear_drag_hint(cx);
                            drop_ws1.update(cx, |this, cx| {
                                this.clear_spring();
                                cx.notify();
                            });
                            pane::drop_files(d.paths.to_vec(), drop_in.clone(), window, cx)
                        })
                        .on_drop(move |d: &ExternalPaths, window, cx| {
                            drop_ws2.update(cx, |this, cx| {
                                this.clear_spring();
                                cx.notify();
                            });
                            pane::drop_files(d.paths().to_vec(), drop_ext.clone(), window, cx)
                        })
                        .on_click(move |_, window, cx| {
                            nav_ws.update(cx, |this, cx| this.navigate(path.clone(), window, cx));
                        })
                        .child({
                            let toggle_label: SharedString =
                                if row.open { tr("Свернуть").into() } else { tr("Развернуть").into() };
                            div()
                                .id(("tree-toggle", i))
                                .role(Role::Button)
                                .aria_label(toggle_label.clone())
                                .cursor_pointer()
                                .w(crate::ui::s(14.))
                                .flex_shrink_0()
                                .tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(toggle_label.clone()).build(window, cx)
                                })
                                .when(row.has_children != Some(false), |d| {
                                    d.child(
                                        Icon::new(if row.open { IconName::ChevronDown } else { IconName::ChevronRight })
                                            .size_3()
                                            .text_color(muted),
                                    )
                                })
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    toggle_ws.update(cx, |this, cx| {
                                        this.tree.toggle(&toggle_path, open);
                                        cx.notify();
                                    });
                                })
                        })
                        .child(icon)
                        .child(div().flex_1().min_w_0().truncate().child(row.label.clone()))
                })
                .collect()
        })
        .flex_1()
        .px_1()
        .py_1()
    }

    fn load_tree(&mut self, dirs: Vec<PathBuf>, cx: &mut Context<Self>) {
        let dirs = self.tree.start_loading(dirs);
        if dirs.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let loaded = cx.background_spawn(async move { crate::tree::list_children(dirs) }).await;
            let _ = this.update(cx, |this, cx| {
                this.tree.finish_loading(loaded);
                cx.notify();
            });
        })
        .detach();
    }

    fn render_shelf_card(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        use crate::shelf;

        let (paths, folders) = shelf::snapshot(cx);
        let count = paths.len();
        let theme = cx.theme();
        let (muted, primary, border, accent) = (theme.muted_foreground, theme.primary, theme.border, theme.accent);
        let hint = trf("Полка  {}", &[&keymap::shortcut("OpenShelf", cx)]);
        let header = h_flex()
            .id("sb-dock-shelf")
            .role(Role::Button)
            .aria_label(trf("Полка: {}", &[&count]))
            .items_center()
            .gap_1()
            .rounded_sm()
            .cursor_pointer()
            .hover(move |s| s.bg(accent))
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(hint.clone()).build(window, cx))
            .child(Icon::new(Lucide::Layers).size_3p5().text_color(if count > 0 { primary } else { muted }))
            .when(!compact, |d| d.child(div().flex_1().font_weight(FontWeight::MEDIUM).child(tr("Полка"))))
            .when(count > 0, |d| {
                d.child(div().rounded_full().bg(accent).px_1().text_xs().child(count.to_string()))
            })
            .on_click(cx.listener(|this, _, window, cx| this.on_open_shelf(&OpenShelf, window, cx)));
        if compact {
            return header.flex_col().justify_center().w(crate::ui::s(31.)).py_1().flex_shrink_0().into_any_element();
        }

        let card = v_flex()
            .id("sidebar-shelf-card")
            .flex_shrink_0()
            .m_1()
            .p_1p5()
            .gap_1()
            .text_xs()
            .rounded_md()
            .border_1()
            .border_color(border)
            .drag_over::<DraggedFiles>(move |s, _, _, _| s.border_dashed().border_color(primary).bg(accent))
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_dashed().border_color(primary).bg(accent))
            .on_drop(|d: &DraggedFiles, _, cx| {
                shelf::add_items(d.paths.to_vec(), cx);
            })
            .on_drop(|d: &ExternalPaths, _, cx| {
                shelf::add_items(d.paths().to_vec(), cx);
            })
            .child(header);
        if count == 0 {
            return card.child(div().text_color(muted).child(tr("Перетащите файлы на Полку"))).into_any_element();
        }

        let mut stack = v_flex()
            .id("sidebar-shelf-stack")
            .cursor(CursorStyle::OpenHand)
            .rounded_sm()
            .hover(move |s| s.bg(accent));
        for (path, folder) in paths.iter().zip(folders) {
            stack = stack.child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(Icon::new(if folder { IconName::Folder } else { IconName::File }).size_3().text_color(muted))
                    .child(div().flex_1().min_w_0().truncate().child(fs::display_name(path))),
            );
        }
        if count > shelf::PREVIEW_LEN {
            stack = stack.child(
                div().self_start().rounded_full().px_1().bg(accent).text_color(muted)
                    .child(trf("+{} ещё", &[&(count - shelf::PREVIEW_LEN)])),
            );
        }
        let visual = pane::DragVisual::from_paths(paths.as_ref(), &folders);
        let stack = stack.on_drag(DraggedFiles { paths }, move |d, _, _, cx| {
            let label = match d.paths.as_ref() {
                [one] => fs::display_name(one),
                many => trf("Файлов: {}", &[&many.len()]),
            };
            let visual = visual.clone();
            let preview = pane::DragPreview::new(label, false, visual, cx);
            cx.new(move |_| preview)
        });

        let pane = self.pane().read(cx);
        let disabled = !pane.caps().has(crate::location::LocationCaps::PASTE);
        let mut card = card.child(stack);
        for (id, label, op) in [
            ("sb-shelf-copy", tr("Копировать сюда"), ops::FileOp::Copy),
            ("sb-shelf-move", tr("Переместить сюда"), ops::FileOp::Move),
        ] {
            card = card.child(
                Button::new(id)
                    .xsmall()
                    .label(label)
                    .disabled(disabled)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let target = this.pane().read(cx).path.clone();
                        shelf::transfer(op, target, cx);
                    })),
            );
        }
        card.child(
            Button::new("sb-shelf-clear")
                .xsmall()
                .ghost()
                .label(tr("Очистить"))
                .on_click(|_, _, cx| shelf::clear(cx)),
        ).into_any_element()
    }

    /// Compact colored-tags section for the sidebar (shown with `ui.feat_tags`).
    fn tag_section(&self, compact: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !crate::settings::General::get(cx).ui.feat_tags {
            return None;
        }
        let (defs, counts): (Vec<folderfox_core::tags::TagDef>, std::collections::BTreeMap<String, usize>) = cx
            .try_global::<crate::tags::TagsGlobal>()
            .map(|g| (g.0.defs.clone(), g.0.counts()))
            .unwrap_or_default();
        if defs.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let (accent, muted) = (theme.accent, theme.muted_foreground);
        let current_filter = self.pane().read(cx).filter.read(cx).value().trim().to_lowercase();
        let mut section = v_flex().flex_shrink_0().gap_0p5().child(
            div()
                .px_2()
                .pt_5()
                .pb_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if compact { transparent_black() } else { muted })
                .whitespace_nowrap()
                .overflow_hidden()
                .child(tr("Теги")),
        );
        for (i, def) in defs.into_iter().enumerate() {
            let active = current_filter == format!("tag:{}", def.id.to_lowercase());
            let tag_id = def.id.clone();
            let rgb_val = u32::from_str_radix(&def.color, 16).unwrap_or(0x3b82f6);
            let count = counts.get(&def.id).copied().unwrap_or(0);
            let label = crate::tags::shown_name(&def);
            let tip: SharedString = if count > 0 { format!("{label} ({count})") } else { label.clone() }.into();
            section = section.child(
                h_flex()
                    .id(("sidebar-tag", i))
                    .role(Role::Button)
                    .aria_label(tip.clone())
                    .aria_selected(active)
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                    .px_2()
                    .py_1()
                    .gap_2()
                    .rounded_md()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(accent))
                    .when(active, move |s| s.bg(accent).font_weight(FontWeight::MEDIUM))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let pane = this.pane().clone();
                        pane.update(cx, |p, cx| p.toggle_tag_filter(&tag_id, window, cx));
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(crate::ui::s(10.))
                            .h(crate::ui::s(10.))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(gpui_kit::rgb(rgb_val)),
                    )
                    .child(div().flex_1().min_w_0().truncate().when(compact, |d| d.text_color(transparent_black())).child(label))
                    .when(!compact && count > 0, |d| {
                        d.child(div().flex_shrink_0().text_xs().text_color(muted).child(count.to_string()))
                    }),
            );
        }
        Some(section.into_any_element())
    }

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

    /// Compact row of saved workspaces at the bottom of the sidebar: circular
    /// accent-colored letter buttons with the workspace name as tooltip.
    fn render_workspaces_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let workspaces = session::load_named_workspaces();
        if workspaces.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let border = theme.border;
        let primary = theme.primary;
        let mut strip = h_flex()
            .id("sidebar-workspaces-strip")
            .w_full()
            .flex_shrink_0()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_1()
            .py_1()
            .border_t_1()
            .border_color(border.opacity(0.6))
            .max_h(crate::ui::s(76.))
            .overflow_y_scroll();
        for (i, ws) in workspaces.into_iter().enumerate() {
            let color = workspace_accent(&ws, primary);
            let ink = ink_on(color);
            let letter: String = ws
                .name
                .trim()
                .chars()
                .next()
                .map(|c| c.to_uppercase().next().unwrap_or(c))
                .unwrap_or('?')
                .to_string();
            let label = ws.name.clone();
            let saved = ws.clone();
            strip = strip.child(
                div()
                    .id(("sb-workspace", i))
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .size(crate::ui::s(22.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(color)
                    .text_color(ink)
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .hover(move |s| s.opacity(0.85))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_named_workspace(&saved, window, cx);
                    }))
                    .child(letter),
            );
        }
        Some(strip.into_any_element())
    }

    /// Vertical tabs at the top of the sidebar (`ui.tab_style == "vertical"`).
    /// `compact` draws only the icons for the collapsed sidebar strip and rail.
    pub(super) fn render_vertical_tabs_section(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (accent, hover_bg, muted, fg, primary, drop_bg, border) = (
            theme.accent,
            theme.list_hover,
            theme.muted_foreground,
            theme.foreground,
            theme.primary,
            theme.drag_border,
            theme.border,
        );
        let mut list = v_flex()
            .id("sidebar-tabs-list")
            .w_full()
            .flex_shrink_0()
            .px_1()
            .pb_1()
            .gap_0p5()
            .overflow_y_scroll()
            .max_h(crate::ui::s(if compact { 132. } else { self.vertical_tabs_h }));
        for (ix, tab) in self.tabs.iter().enumerate() {
            let active = ix == self.active;
            let title = tab.display_title(cx);
            let tip_title = title.clone();
            let is_pinned = tab.pinned;
            let active_pane = tab.active();
            let is_search_tab = active_pane.read(cx).is_search();
            let tab_path = active_pane.read(cx).path.clone();
            let tab_loc = active_pane.read(cx).location().clone();
            let (drop_p1, drop_p2) = (tab_path.clone(), tab_path);
            let group: SharedString = format!("sidebar-tab-{ix}").into();
            let row = h_flex()
                .id(("sidebar-tab", ix))
                .group(group.clone())
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .px_2()
                .py_1()
                .gap_1p5()
                .rounded_md()
                .items_center()
                .cursor_pointer()
                .text_color(if active { fg } else { muted })
                .when(active, move |d| d.bg(accent).font_weight(FontWeight::MEDIUM))
                .when(!active, move |d| d.hover(move |s| s.bg(accent).text_color(fg)))
                .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(drop_bg))
                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                    if !active && ev.bounds.contains(&ev.event.position) {
                        this.arm_spring_tab(ix, window, cx);
                    } else if this.spring_tab == Some(ix) {
                        this.clear_spring();
                    }
                }))
                .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                    if !active && ev.bounds.contains(&ev.event.position) {
                        this.arm_spring_tab(ix, window, cx);
                    } else if this.spring_tab == Some(ix) {
                        this.clear_spring();
                    }
                }))
                .on_drop(cx.listener(move |this, d: &DraggedFiles, window, cx| {
                    cx.stop_propagation();
                    this.clear_spring();
                    pane::drop_files(d.paths.to_vec(), drop_p1.clone(), window, cx);
                }))
                .on_drop(cx.listener(move |this, d: &ExternalPaths, window, cx| {
                    cx.stop_propagation();
                    this.clear_spring();
                    pane::drop_files(d.paths().to_vec(), drop_p2.clone(), window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        window.prevent_default();
                        this.close_overlays(cx);
                        this.activate(ix, window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.close_tab(ix, window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.open_tab_menu(ix, ev.position, window, cx)
                    }),
                )
                .child({
                    let icon_name = if is_search_tab {
                        Lucide::Search
                    } else {
                        match tab_loc {
                            crate::location::Location::Downloads => Lucide::Download,
                            crate::location::Location::DiskUsage(_) => Lucide::ChartPie,
                            crate::location::Location::Git(_) => Lucide::GitBranch,
                            crate::location::Location::Home => Lucide::House,
                            _ => Lucide::Folder,
                        }
                    };
                    Icon::new(icon_name)
                        .size_3p5()
                        .flex_shrink_0()
                        .text_color(if active { primary } else { muted })
                })
                .when(compact, move |d| {
                    d.tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tip_title.clone()).build(window, cx)
                    })
                })
                .when(!compact, move |d| d.child(div().flex_1().min_w_0().truncate().child(title)))
                .when(!compact && is_pinned, move |d| {
                    d.child(Icon::new(Lucide::Pin).size_3().flex_shrink_0().text_color(if active { primary } else { muted }))
                })
                .when(!compact && !is_pinned, |d| {
                    d.child(
                        h_flex()
                            .id(("sidebar-close-tab", ix))
                            .role(Role::Button)
                            .aria_label(tr("Закрыть вкладку"))
                            .when(!active, |d| d.invisible().group_hover(group.clone(), |s| s.visible()))
                            .size(crate::ui::s(18.))
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_color(muted)
                            .hover(move |s| s.bg(hover_bg).text_color(fg))
                            .tooltip(|window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(tr("Закрыть вкладку")).build(window, cx)
                            })
                            .child(Icon::new(IconName::Close).size_3())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    window.prevent_default();
                                    this.close_tab(ix, window, cx);
                                }),
                            ),
                    )
                });
            list = list.child(row);
        }
        let active_resize = self.vertical_tabs_drag.is_some();
        let resize_bar = (!compact).then(|| {
            div()
                .id("sidebar-tabs-resize")
                .flex_shrink_0()
                .w_full()
                .h(crate::ui::s(5.))
                .cursor_row_resize()
                .flex_col()
                .justify_center()
                .hover(move |s| s.bg(primary.opacity(0.25)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.vertical_tabs_drag = Some((f32::from(ev.position.y), this.vertical_tabs_h));
                        cx.notify();
                    }),
                )
                .child(div().h(px(1.)).w_full().bg(if active_resize { primary } else { border.opacity(0.6) }))
        });
        v_flex()
            .w_full()
            .flex_shrink_0()
            .child(
                h_flex()
                    .px_2()
                    .pt_3()
                    .pb_1()
                    .items_center()
                    .justify_between()
                    .when(!compact, move |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(tr("Вкладки")),
                        )
                    })
                    .child(
                        Button::new("sidebar-new-tab")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Plus)
                            .named_tooltip(tr("Новая вкладка"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_overlays(cx);
                                this.on_new_tab(&NewTab, window, cx);
                            })),
                    ),
            )
            .child(list)
            .when_some(resize_bar, |d, bar| d.child(bar))
            .into_any_element()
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

        let heading = |text: &'static str| {
            div()
                .px_2()
                .pt_5()
                .pb_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if compact { transparent_black() } else { muted })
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
                .when(active, move |s| s.bg(accent).font_weight(FontWeight::MEDIUM))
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
        if ui_dock.feat_recycle {
            crate::trash::refresh_non_empty_async();
        }
        let fg = theme.foreground;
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
                            menu.item(
                                PopupMenuItem::new(tr("Очистить корзину"))
                                    .icon(Lucide::Trash)
                                    .on_click(move |_, window, cx| {
                                        crate::pane::confirm_empty_trash(None, None, window, cx);
                                    }),
                            )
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
        let pins = self.pins.clone();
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
        if pins.is_empty() {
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
        let group_members = |pin: &PathBuf| {
            pin_groups
                .iter()
                .any(|g| g.paths.iter().any(|p| crate::util::path_eq(p, pin)))
        };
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
            let def_name = fs::display_name(&pin);
            let shown = crate::place_names::display_or(&pin, def_name.clone(), cx);
            let (alias_p, alias_def) = (pin.clone(), def_name);
            let (alias_p_btn, alias_def_btn) = (alias_p.clone(), alias_def.clone());
            let pin_group: SharedString = format!("pin-row-{i}").into();
            let hop_hint = this.hop_hint_for(&HopTarget::Pin(pin.clone()));
            let menu_ws = cx.weak_entity();
            item(("pin", i).into(), pin, cx)
                .group(pin_group.clone())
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
        let ungrouped: Vec<PathBuf> =
            pins.iter().filter(|p| !group_members(p)).cloned().collect();
        for pin in ungrouped {
            let i = pin_row_idx;
            pin_row_idx += 1;
            list = list.child(render_pin_row(self, i, pin, false, cx));
        }
        for (gi, group) in pin_groups.iter().enumerate() {
            let members: Vec<PathBuf> = pins
                .iter()
                .filter(|p| group.paths.iter().any(|gp| crate::util::path_eq(gp, p)))
                .cloned()
                .collect();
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
        let cloud_profiles = crate::cloud_ui::load_profiles_light().profiles;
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
                // USB sticks and other removable drives known to udisks.
                let unplug = (drive.kind == fs::DriveKind::Removable && drive.device.is_some()).then(|| {
                    let d = drive.clone();
                    Button::new(("unplug", n))
                        .ghost()
                        .xsmall()
                        .icon(IconName::ArrowUp)
                        .named_tooltip(tr("Извлечь"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.eject_removable(d.clone(), window, cx);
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
    pub(super) fn hop_sidebar_shows_pins(&self, window: &Window, cx: &App) -> bool {
        let ui = crate::settings::General::get(cx).ui;
        if !ui.show_sidebar || self.focus_mode || self.sidebar_tree || self.settings_view.is_some() {
            return false;
        }
        // Same layout rules as `render`: a narrow window folds the sidebar to
        // the rail, where the pinned rows are not visible.
        let width = f32::from(window.viewport_size().width) / crate::ui::scale();
        let lists = self.tabs.get(self.active).map_or(1, |t| t.layout.columns()) as f32;
        let need = lists * PANE_MIN_W + (lists - 1.) * SPLITTER_W;
        let preview_right = self.preview.is_some() && !self.preview_bottom;
        let preview_w = if preview_right { self.preview_w + SPLITTER_W } else { 0. };
        let narrow = width < 720. || (width - (self.sidebar_w + SPLITTER_W) - preview_w < need);
        let effective_rail = self.rail_collapsed || narrow;
        !effective_rail
    }

    /// Pointer over the hover strip (`part` 0) or the slid-out panel (1):
    /// open after a short dwell, close a little after the pointer leaves both.
    pub(super) fn peek_hover(&mut self, part: usize, over: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.peek_over[part] = over;
        let want = self.peek_over.iter().any(|o| *o);
        if want == self.sidebar_peek {
            self._peek_task = None;
            return;
        }
        let delay = if want { 150 } else { 220 };
        self._peek_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(delay)).await;
            let _ = this.update(cx, |this, cx| {
                let want = this.peek_over.iter().any(|o| *o);
                if this.sidebar_peek != want {
                    this.sidebar_peek = want;
                    cx.notify();
                }
            });
        }));
    }

    /// Width of the collapsed hover sidebar (design px).
    pub(super) const STRIP_W: f32 = 48.;

    /// The collapsed hover sidebar: a narrow clip of the compact sidebar, so
    /// its icons sit exactly where the full panel draws them. Hovering it lets
    /// the full panel grow out of it (`render_sidebar_peek`).
    pub(super) fn render_sidebar_strip(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (bg, border) = (crate::glass::panel(cx), theme.border);
        div()
            .id("sidebar-strip")
            .w(crate::ui::s(Self::STRIP_W))
            .h_full()
            .flex_shrink_0()
            .bg(bg)
            .border_r_1()
            .border_color(border)
            .overflow_hidden()
            .on_hover(cx.listener(|this, over: &bool, window, cx| this.peek_hover(0, *over, window, cx)))
            // Row icons end at ~30 px; labels start at ~38 px. Clip in between.
            .child(div().w(crate::ui::s(31.)).h_full().overflow_hidden().child(self.render_sidebar_as(true, window, cx)))
            .into_any_element()
    }

    /// The full sidebar growing out of the strip over the files: same left
    /// edge, so its icons do not move; only the width animates.
    pub(super) fn render_sidebar_peek(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let full = crate::ui::s(self.sidebar_w);
        let strip = crate::ui::s(Self::STRIP_W);
        div()
            .id("sidebar-peek")
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(full)
            .overflow_hidden()
            .occlude()
            // It lies over the files, so it is solid on glass too.
            .bg(cx.theme().sidebar)
            .shadow_lg()
            .on_hover(cx.listener(|this, over: &bool, window, cx| this.peek_hover(1, *over, window, cx)))
            .child(self.render_sidebar(window, cx))
            .with_animation(
                "sidebar-peek-grow",
                Animation::new(crate::motion::SLOW).with_easing(crate::motion::ease),
                move |d, t| d.w(strip + (full - strip) * t),
            )
            .into_any_element()
    }
}
