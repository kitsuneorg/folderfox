//! Sidebar filter bar, folder tree, shelf card and tags.

use super::*;

impl Workspace {
    /// Kind chips, size and date bands and grouping for the active pane.
    pub(in crate::workspace) fn render_filter_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
    pub(in crate::workspace) fn render_tree(&self, current: &Path, cx: &mut Context<Self>) -> impl IntoElement {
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
        let pill = cx.theme().primary;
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
                        // TreeViewItem: 32 px rows, 4 px corners, the accent pill.
                        .when(crate::ui::fluent(), |d| {
                            d.h(crate::ui::s(32.)).rounded(crate::ui::s(4.)).items_center().when(selected, |d| {
                                d.relative().child(crate::pane::selection_indicator(pill))
                            })
                        })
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

    pub(super) fn render_shelf_card(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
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
    pub(super) fn tag_section(&self, compact: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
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
        let (accent, muted, fg) = (theme.accent, theme.muted_foreground, theme.foreground);
        let (current_filter, current_search) = {
            let p = self.pane().read(cx);
            (
                p.filter.read(cx).value().trim().to_lowercase(),
                p.search.as_deref().unwrap_or("").trim().to_lowercase(),
            )
        };
        let mut header = h_flex()
            .px_2()
            .pt_5()
            .pb_1()
            .items_center()
            .justify_between()
            .gap_1()
            .when(crate::ui::fluent(), |d| d.px(crate::ui::s(16.)).pt_4().pb_2())
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if compact { transparent_black() } else { muted })
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .when(crate::ui::fluent(), |d| {
                        d.text_sm().when(!compact, |d| d.text_color(fg))
                    })
                    .child(tr("Теги")),
            );
        if !compact {
            header = header.child(
                Button::new("sidebar-tags-manage")
                    .xsmall()
                    .ghost()
                    .tooltip(tr("Управление тегами"))
                    .icon(Lucide::Settings2)
                    .on_click(|_, window, cx| crate::tags::open_manager(window, cx)),
            );
        }
        let mut section = v_flex().flex_shrink_0().gap_0p5().child(header);
        for (i, def) in defs.into_iter().enumerate() {
            let id_low = def.id.to_lowercase();
            let active = current_search == format!("alltag:{id_low}")
                || current_search == format!("tag*:{id_low}")
                || current_filter == format!("tag:{id_low}");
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
                    .when(active, move |s| s.bg(accent).when(!crate::ui::fluent(), |s| s.font_weight(FontWeight::MEDIUM)))
                    .map(crate::design::fluent_ui::nav_line)
                    .map(|d| crate::design::fluent_ui::nav_selected(d, active, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let pane = this.pane().clone();
                        pane.update(cx, |p, cx| p.search_tag_global(&tag_id, window, cx));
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
}
