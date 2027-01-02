//! The Home page.

use super::*;

/// Session-scoped set of collapsed section keys on the Home page.
#[derive(Default)]
struct HomeCollapsed(std::collections::HashSet<&'static str>);
impl Global for HomeCollapsed {}

fn home_section_collapsed(key: &'static str, cx: &App) -> bool {
    cx.try_global::<HomeCollapsed>().is_some_and(|s| s.0.contains(key))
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
    pub(in crate::workspace) fn render_home(&self, pane: &Entity<FilePane>, cx: &mut Context<Self>) -> AnyElement {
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
        let section_hdr = |key: &'static str, title: &'static str, cx: &App| {
            let collapsed = home_section_collapsed(key, cx);
            h_flex()
                .id(SharedString::from(format!("home-sec-hdr-{key}")))
                .role(Role::Button)
                .aria_label(title)
                .gap_1()
                .pb_1p5()
                .items_center()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .cursor_pointer()
                .hover(move |d| d.text_color(fg))
                .child(Icon::new(if collapsed { Lucide::ChevronRight } else { Lucide::ChevronDown }).size_3())
                .child(title)
                .on_click(move |_, _, cx| {
                    let state = cx.default_global::<HomeCollapsed>();
                    if !state.0.remove(key) {
                        state.0.insert(key);
                    }
                    cx.refresh_windows();
                })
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
            let qa_collapsed = home_section_collapsed("quick_access", cx);
            left_col = left_col.child(
                v_flex()
                    .child(section_hdr("quick_access", tr("Быстрый доступ"), cx))
                    .when(!qa_collapsed, |d| d.child(places_list)),
            );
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
            let pins_collapsed = home_section_collapsed("pinned", cx);
            left_col = left_col.child(
                v_flex()
                    .child(section_hdr("pinned", tr("Закреплённые"), cx))
                    .when(!pins_collapsed, |d| d.child(pins_list)),
            );
            left_any = true;
        }

        if ui.home_clouds {
            let cloud_profiles = crate::cloud_store::load_profiles_light().profiles;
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
                let clouds_collapsed = home_section_collapsed("clouds", cx);
                left_col = left_col.child(
                    v_flex()
                        .child(section_hdr("clouds", tr("Облака и сеть"), cx))
                        .when(!clouds_collapsed, |d| d.child(cloud_list)),
                );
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
            let recent_collapsed = home_section_collapsed("recent", cx);
            right_col = right_col
                .child(section_hdr("recent", tr("Недавние папки"), cx))
                .when(!recent_collapsed, |d| d.child(recent_list));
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
                let collapsed = home_section_collapsed("storage", cx);
                d.child(
                    v_flex()
                        .w_full()
                        .child(section_hdr("storage", tr("Хранилище"), cx))
                        .when(!collapsed, |d| d.child(storage_rows)),
                )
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
}
