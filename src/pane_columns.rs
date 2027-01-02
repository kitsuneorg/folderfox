//! Sorting, column headers and item handlers.

use super::*;

/// Drag payload for reordering dynamic Windows/plugin property columns.
struct DraggedPropColumn(String);

impl FilePane {
    pub fn sort_state(&self) -> (usize, bool) {
        self.sort_before_feed.unwrap_or((self.listing.sort_col, self.listing.sort_desc))
    }

    pub fn set_sort_state(&mut self, col: usize, desc: bool, cx: &mut Context<Self>) {
        if self.sort_before_feed.is_some() {
            if col <= COL_CLOUD_STATUS {
                self.sort_before_feed = Some((col, desc));
            }
            return;
        }
        if col <= COL_CLOUD_STATUS && (self.listing.sort_col != col || self.listing.sort_desc != desc || self.prop_sort.is_some()) {
            self.prop_sort = None;
            self.listing.sort_col = col;
            self.listing.sort_desc = desc;
            if self.listing.sort_secondary.is_some_and(|(c, _)| c == col) {
                self.listing.sort_secondary = None;
            }
            self.freeze_order = false;
            let keep = self.cursor_entry().map(|e| e.key());
            self.after_rebuild(keep, None, false, true, false, cx);
        }
    }

    /// The order on screen (a photo library has its own).
    pub fn shown_sort(&self) -> (usize, bool) {
        (self.listing.sort_col, self.listing.sort_desc)
    }

    pub fn sort_as(&mut self, col: usize, desc: bool, cx: &mut Context<Self>) {
        self.prop_sort = None;
        (self.listing.sort_col, self.listing.sort_desc) = (col, desc);
        if self.listing.sort_secondary.is_some_and(|(c, _)| c == col) {
            self.listing.sort_secondary = None;
        }
        self.freeze_order = false;
        let keep = self.cursor_entry().map(|e| e.key());
        self.after_rebuild(keep, None, false, true, false, cx);
        self.resort_search(cx);
    }

    #[cfg(test)]
    pub(super) fn sort_by(&mut self, col: usize, cx: &mut Context<Self>) {
        self.sort_by_with_shift(col, false, cx);
    }

    fn sort_by_with_shift(&mut self, col: usize, shift: bool, cx: &mut Context<Self>) {
        self.prop_sort = None;
        apply_header_sort(
            &mut self.listing.sort_col,
            &mut self.listing.sort_desc,
            &mut self.listing.sort_secondary,
            col,
            shift,
        );
        self.freeze_order = false;
        let keep = self.cursor_entry().map(|e| e.key());
        self.after_rebuild(keep, None, false, true, false, cx);
        self.resort_search(cx);
    }

    fn sort_by_prop(&mut self, canon: String, cx: &mut Context<Self>) {
        if self.listing.group != Group::None {
            return;
        }
        let desc = match &self.prop_sort {
            Some((cur, cur_desc)) if cur == &canon => !*cur_desc,
            _ => false,
        };
        self.prop_sort = Some((canon.clone(), desc));
        self.freeze_order = false;
        let prop_cols = crate::prop_chooser::active_columns(cx);
        self.listing.apply_prop_sort(&canon, desc, &prop_cols, &self.prop_cache, &self.path);
        self.rows_rev = self.rows_rev.wrapping_add(1);
        cx.notify();
    }

    /// FolderFox Canvas-First folder header: 20px folder title, subtle item count,
    /// and quiet inline view/create controls (no Explorer double toolbar).
    pub(super) fn render_canvas_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (fg, muted, border) = (
            theme.foreground,
            theme.muted_foreground,
            crate::design::resolve::ResolvedDesign::get(cx).border_color(theme.border),
        );
        let title = self.title();
        let total = self.listing.rows.len().saturating_sub(usize::from(self.listing.has_parent_row()));
        let hidden_on = crate::settings::General::get(cx).show_hidden;
        let is_grid = self.level().kind != ViewKind::Details;
        let is_search = self.search.is_some();
        let count_text = if self.loading {
            tr("Загрузка…").to_string()
        } else if is_search {
            trf("Найдено: {}", &[&total])
        } else {
            trf("{} шт.", &[&total])
        };

        h_flex()
            .id("pane-canvas-header")
            .w_full()
            .px_3()
            .pt_2p5()
            .pb_1p5()
            .gap_3()
            .items_center()
            .when(is_grid, |d| d.border_b_1().border_color(border))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2p5()
                    .items_baseline()
                    .child(
                        div()
                            .text_size(crate::ui::s(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .child(count_text),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .items_center()
                    .when(!is_search, |d| {
                        d.child(
                            Button::new("canvas-new-folder")
                                .ghost()
                                .xsmall()
                                .icon(Lucide::FolderPlus)
                                .named_tooltip(tr("Новая папка (Ctrl+Shift+N)"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.on_new_folder(&NewFolder, window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("canvas-hidden")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::EyeOff)
                            .selected(hidden_on)
                            .named_tooltip(tr("Показывать скрытые файлы (Ctrl+H)"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_hidden(cx);
                            })),
                    )
                    .child(div().w(px(1.)).h(crate::ui::s(14.)).mx_0p5().bg(border))
                    .child(
                        Button::new("canvas-view-list")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::List)
                            .selected(!is_grid)
                            .named_tooltip(tr("Таблица"))
                            .on_click(cx.listener(|this, _, _, cx| this.show_table(cx))),
                    )
                    .child(
                        Button::new("canvas-view-grid")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::LayoutGrid)
                            .selected(is_grid)
                            .named_tooltip(tr("Плитка"))
                            .on_click(cx.listener(|this, _, _, cx| this.show_grid(cx))),
                    ),
            )
    }

    /// Which columns stand next to the name (by column index). In a narrow
    /// pane whole columns go, optional ones first, then Type, then date, then
    /// size, so the name keeps its least width and is never cut to a few letters.
    pub(super) fn shown_cols(&self, cx: &App) -> [bool; 6] {
        let cols = self.columns(cx);
        let mut shown = [true; 6];
        shown[COL_LINK_TARGET] = cols.show_link_target;
        shown[COL_CLOUD_STATUS] = cols.show_cloud_status;
        let avail = self.list_w.get();
        if avail <= 0. {
            return shown;
        }
        for drop in [COL_CLOUD_STATUS, COL_LINK_TARGET, COL_TYPE, COL_MODIFIED, COL_SIZE] {
            if avail >= crate::ui::sf(cols.width(COL_NAME) + self.other_columns_w(&cols, shown, cx)) {
                break;
            }
            if self.resizing.is_some_and(|(col, _, _)| col == drop) {
                continue;
            }
            shown[drop] = false;
        }
        shown
    }

    pub(super) fn columns(&self, cx: &App) -> crate::columns::Columns {
        let mut cols = self.col_live.clone().unwrap_or_else(|| {
            cx.try_global::<crate::settings::General>().map(|g| g.columns.clone()).unwrap_or_default()
        });
        cols.type_min = if self.search.is_some() || self.in_trash() { 260. } else { 0. };
        cols.date_width = self.date_width;
        cols
    }

    /// Everything in a row but the name column, in design px.
    fn other_columns_w(&self, cols: &crate::columns::Columns, shown: [bool; 6], cx: &App) -> f32 {
        let props: f32 = crate::prop_chooser::active_columns(cx).iter().map(|c| c.width).sum();
        let own: f32 = cols.order_all().iter().filter(|c| shown[**c]).map(|c| cols.width(*c)).sum();
        own + props + 14. + LIST_SCROLL_W
    }

    /// Fixed width of the name column in design px; None = it fills the row.
    pub(super) fn name_col_w(&self, cols: &crate::columns::Columns, shown: [bool; 6], cx: &App) -> Option<f32> {
        let avail = self.list_w.get() / crate::ui::scale();
        cols.name_width(avail, self.other_columns_w(cols, shown, cx), self.listing.longest)
    }

    /// Keeps the columns as dragged, for every pane and the next start.
    pub(super) fn end_resize(&mut self, cx: &mut Context<Self>) {
        self.end_scrub(cx);
        if self.resizing.take().is_some()
            && let Some(cols) = self.col_live.take()
        {
            change_columns(move |c| *c = cols, cx);
        }
    }

    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (
            theme.muted_foreground,
            crate::design::resolve::ResolvedDesign::get(cx).border_color(theme.border),
        );
        let (sort_col, desc) = (self.listing.sort_col, self.listing.sort_desc);
        let sort_secondary = self.listing.sort_secondary;
        let prop_sort = self.prop_sort.clone();
        let show_checkboxes = crate::settings::General::get(cx).selection_checkboxes;
        let selectable_count = self.listing.rows.len().saturating_sub(usize::from(self.listing.has_parent_row()));
        let all_selected = selectable_count > 0 && self.sel_stats.0 >= selectable_count;
        let shown = self.shown_cols(cx);
        let cols = self.columns(cx);
        let name_w = self.name_col_w(&cols, shown, cx);
        let list_w = self.list_w.get() / crate::ui::scale();
        // Where a drag of the name's edge starts from.
        let name_now = name_w.unwrap_or((list_w - self.other_columns_w(&cols, shown, cx)).max(cols.width(COL_NAME)));
        let drop_bg = theme.drag_border;
        let order: Vec<usize> = std::iter::once(COL_NAME).chain(cols.order_all()).filter(|c| shown[*c]).collect();
        let prop_cols = crate::prop_chooser::active_columns(cx);
        let last_own = order.last().copied();
        let has_props = !prop_cols.is_empty();
        let pane_entity = cx.entity();
        let show_link_target = cols.show_link_target;
        let show_cloud_status = cols.show_cloud_status;
        let columns_menu = Button::new("columns-menu")
            .ghost()
            .xsmall()
            .icon(Lucide::Columns3)
            .named_tooltip(tr("Колонки"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let pane_entity_link = pane_entity.clone();
                let pane_entity_cloud = pane_entity.clone();
                menu.item(
                    PopupMenuItem::new(tr(COLUMNS[COL_LINK_TARGET]))
                        .checked(show_link_target)
                        .on_click(move |_, _, cx| {
                            let _ = pane_entity_link.update(cx, |_, cx| {
                                change_columns(|c| c.show_link_target = !c.show_link_target, cx);
                                cx.notify();
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr(COLUMNS[COL_CLOUD_STATUS]))
                        .checked(show_cloud_status)
                        .on_click(move |_, _, cx| {
                            let _ = pane_entity_cloud.update(cx, |_, cx| {
                                change_columns(|c| c.show_cloud_status = !c.show_cloud_status, cx);
                                cx.notify();
                            });
                        }),
                )
            });
        h_flex()
            .relative()
            .h(crate::ui::s(28.))
            .flex_shrink_0()
            // Mirror the uniform list's left padding and the row's own
            // padding/border below, so column edges line up with the rows.
            .pl_1()
            .pr(crate::ui::s(LIST_SCROLL_W))
            .border_b_1()
            .border_color(border)
            .text_size(crate::ui::s(LIST_SMALL))
            .text_color(muted)
            .child(
                h_flex()
                    .h_full()
                    .when(name_w.is_some(), |d| d.flex_shrink_0())
                    .when(name_w.is_none(), |d| d.flex_1())
                    .px_1()
                    .border_1()
                    .border_color(transparent_black())
                    .children(order.into_iter().map(|c| {
                let width = if c == COL_NAME { name_now } else { cols.width(c) };
                let header_body = h_flex()
                    .id(("th", c))
                    .size_full()
                    .px_2()
                    .gap_1()
                    .overflow_hidden()
                    .cursor_pointer()
                    .when(has_props || Some(c) != last_own, |d| d.border_r_1().border_color(border))
                    .when(c == COL_SIZE, |d| d.justify_end())
                    .when(c == COL_NAME && show_checkboxes, |d| {
                        d.child(
                            div()
                                .id("th-select-all-wrap")
                                .flex()
                                .items_center()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    if all_selected {
                                        this.selected.clear();
                                        this.refresh_sel_stats();
                                        cx.notify();
                                    } else {
                                        this.on_select_all(&SelectAll, window, cx);
                                    }
                                }))
                                .child(
                                    gpui_kit::component::checkbox::Checkbox::new("th-select-all")
                                        .checked(all_selected)
                                        .accessibility_label(if all_selected { tr("Снять выделение") } else { tr("Выделить всё") }),
                                ),
                        )
                    })
                    .child(match c {
                        COL_TYPE if self.search.is_some() => tr("Папка"),
                        COL_TYPE if self.in_trash() => tr("Откуда"),
                        COL_MODIFIED if self.in_trash() => tr("Удалён"),
                        _ => tr(COLUMNS[c]),
                    })
                    .when(c == sort_col && prop_sort.is_none(), |d| {
                        d.child(
                            Icon::new(if desc { IconName::ChevronDown } else { IconName::ChevronUp })
                                .size_3(),
                        )
                    })
                    .when(c != sort_col && sort_secondary.is_some_and(|(sc, _)| sc == c), |d| {
                        let sec_desc = sort_secondary.is_some_and(|(_, d)| d);
                        d.child(
                            h_flex()
                                .items_center()
                                .gap_0p5()
                                .child(
                                    Icon::new(if sec_desc { IconName::ChevronDown } else { IconName::ChevronUp })
                                        .size(crate::ui::s(9.))
                                        .text_color(muted.opacity(0.65)),
                                )
                                .child(
                                    div()
                                        .text_size(crate::ui::s(8.))
                                        .text_color(muted.opacity(0.75))
                                        .child("2"),
                                ),
                        )
                    })
                    .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                        if this.resizing.is_some() {
                            return;
                        }
                        this.sort_by_with_shift(c, ev.modifiers().shift, cx)
                    }))
                    // A header dropped on another one takes its place.
                    .when(c != COL_NAME, |d| {
                        d.on_drag(DraggedColumn(c), |col, _, _, cx| {
                            let preview = DragPreview::new(
                                tr(COLUMNS[col.0]),
                                false,
                                DragVisual::Icon(Lucide::Columns3),
                                cx,
                            );
                            cx.new(move |_| preview)
                        })
                    })
                    .drag_over::<DraggedColumn>(move |s, _, _, _| s.bg(drop_bg))
                    .on_drop(cx.listener(move |_, col: &DraggedColumn, _, cx| {
                        let col = col.0;
                        change_columns(move |cols| cols.move_to(col, c), cx);
                    }));
                // Keep the resize handle outside `on_drag` and `overflow_hidden`
                // so dragging a divider never gets hijacked by column reordering.
                div()
                    .relative()
                    .h_full()
                    .when(c == COL_NAME && name_w.is_none(), |d| {
                        d.flex_1().min_w(crate::ui::s(cols.width(c)))
                    })
                    .when(c != COL_NAME || name_w.is_some(), |d| {
                        d.w(crate::ui::s(width)).flex_shrink_0()
                    })
                    .child(header_body)
                    .child(
                        div()
                            .id(("resize", c))
                            .absolute()
                            .top_0()
                            .right(crate::ui::s(-4.))
                            .h_full()
                            .w(crate::ui::s(10.))
                            .cursor_col_resize()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    window.prevent_default();
                                    if cx.has_active_drag() {
                                        cx.stop_active_drag(window);
                                    }
                                    if ev.click_count == 2 {
                                        (this.resizing, this.col_live) = (None, None);
                                        change_columns(move |cols| cols.reset_width(c), cx);
                                        return;
                                    }
                                    this.resizing = Some((c, ev.position.x, px(width)));
                                }),
                            ),
                    )
            }))
            .children(prop_cols.into_iter().enumerate().map(|(pi, col)| {
                let canon_click = col.canonical.clone();
                let canon_drag = col.canonical.clone();
                let canon_drop = col.canonical.clone();
                let label_text = crate::i18n::label(&col.label).to_string();
                let drag_label = label_text.clone();
                let active_dir = prop_sort
                    .as_ref()
                    .filter(|(c, _)| c == &col.canonical)
                    .map(|(_, d)| *d);
                h_flex()
                    .id(("th-prop", pi))
                    .w(crate::ui::s(col.width))
                    .h_full()
                    .flex_shrink_0()
                    .px_2()
                    .gap_1()
                    .items_center()
                    .cursor_pointer()
                    .border_r_1()
                    .border_color(border)
                    .overflow_hidden()
                    .child(div().min_w_0().truncate().child(label_text))
                    .when_some(active_dir, |d, is_desc| {
                        d.child(
                            Icon::new(if is_desc { IconName::ChevronDown } else { IconName::ChevronUp })
                                .size_3()
                                .flex_shrink_0(),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sort_by_prop(canon_click.clone(), cx);
                    }))
                    .on_drag(DraggedPropColumn(canon_drag), move |_, _, _, cx| {
                        let preview = DragPreview::new(
                            SharedString::from(drag_label.clone()),
                            false,
                            DragVisual::Icon(Lucide::Columns3),
                            cx,
                        );
                        cx.new(move |_| preview)
                    })
                    .drag_over::<DraggedPropColumn>(move |s, _, _, _| s.bg(drop_bg))
                    .on_drop(cx.listener(move |_, drag: &DraggedPropColumn, _, cx| {
                        let g = cx.default_global::<crate::prop_chooser::PropColsGlobal>();
                        if folderfox_core::propcols::move_column(&mut g.columns, &drag.0, &canon_drop) {
                            if let Some(path) = crate::util::config_dir().map(|d| d.join("propcols.json")) {
                                let _ = crate::util::write_json_atomic(&path, g, false);
                            }
                            cx.refresh_windows();
                        }
                    }))
            }))
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right(crate::ui::s(1.))
                    .h_full()
                    .flex()
                    .items_center()
                    .child(columns_menu),
            )
    }

    /// Mouse selection, drag source and drop target behaviour shared by
    /// table rows and grid cells.
    #[allow(clippy::too_many_arguments)]
    /// What dragging entry `e` carries: the whole selection when it is selected.
    fn dragged_for(&self, e: &Entry, selected: bool, selection: &Arc<[PathBuf]>) -> DraggedFiles {
        // Taking something out of the Recycle Bin is "Restore". The synthetic
        // ".." parent row is never dragged out as a real folder.
        if self.in_trash() || is_parent_entry(e) {
            return DraggedFiles { paths: Arc::from([]) };
        }
        DraggedFiles {
            paths: if selected { Arc::clone(selection) } else { Arc::from([self.entry_path(e)]) },
        }
    }

    pub(super) fn item_handlers(
        &self,
        el: Stateful<Div>,
        row: usize,
        e: &Entry,
        selected: bool,
        selection: &Arc<[PathBuf]>,
        drop_bg: Hsla,
        drag: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let path = self.entry_path(e);
        let dragged = self.dragged_for(e, selected, selection);
        let drag_visual = DragVisual::from_entry(&self.path, e, path.clone(), dragged.paths.len());
        let in_archive = matches!(self.loc, crate::location::Location::ArchiveEntry { .. });
        // Nothing is put into a folder that lies in the Recycle Bin.
        let is_dir = e.is_dir && !self.in_trash() && !is_parent_entry(e);
        // Writable archive files (zip, 7z, tar) accept dropped files too.
        let accepts_archive_drop = self.archive_drops_enabled
            && !e.is_dir
            && !self.in_trash()
            && fs::archive::writable_name(&e.name_lower);
        let accepts_drop = is_dir || accepts_archive_drop;
        let hover_path = path.clone();
        let (drop_dir, ext_dir, hint_dir, spring_dir1, spring_dir2) =
            (path.clone(), path.clone(), path.clone(), path.clone(), path);
        el.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.clear_hover_card(cx);
                this.focus(window, cx);
                this.pending_collapse = None;
                if ev.click_count == 2 {
                    this.open_row(row, window, cx);
                } else if ev.modifiers.control || ev.modifiers.secondary(cx) {
                    this.toggle_row(row, cx);
                } else if !ev.modifiers.shift && this.is_selected(row) && this.selected.len() > 1 {
                    // Keep the selection for a possible drag.
                    this.cursor = Some(row);
                    this.pending_collapse = Some(row);
                    cx.notify();
                } else {
                    this.set_cursor(row, ev.modifiers.shift, cx);
                }
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseUpEvent, _, cx| {
                if this.pending_collapse.take() == Some(row) {
                    this.set_cursor(row, false, cx);
                }
            }),
        )
        .when(drag, |d| drag_source(d, dragged, drag_visual, in_archive))
        // Folders and writable archives accept drops; folders also spring-open
        // after hovering a drag for ~600 ms.
        .when(accepts_drop, |d| {
            d.drag_over::<DraggedFiles>(move |style, _, _, _| {
                style.bg(drop_bg.opacity(0.18)).border_1().border_color(drop_bg)
            })
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.bg(drop_bg.opacity(0.18)).border_1().border_color(drop_bg)
                })
                // Runs after the listener of the pane's background, which has
                // set the hint of the pane's folder or dropped the old one.
                .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                    if ev.bounds.contains(&ev.event.position) {
                        this.clear_ghost_drop(cx);
                        let mods = window.modifiers();
                        let paths = ev.drag(cx).paths.clone();
                        show_drag_hint(&paths, &hint_dir, Some(cx.entity_id()), mods.shift, mods.control, cx);
                    }
                }))
                .when(is_dir, |d| {
                    d.on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                        if ev.bounds.contains(&ev.event.position) {
                            this.clear_ghost_drop(cx);
                            if !ev.drag(cx).paths.iter().any(|p| crate::util::path_eq(p, &spring_dir1)) {
                                this.arm_spring_folder(spring_dir1.clone(), window, cx);
                            }
                        } else if this.spring_target.as_ref() == Some(&spring_dir1) {
                            this.clear_spring();
                        }
                    }))
                    .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                        if ev.bounds.contains(&ev.event.position) {
                            this.clear_ghost_drop(cx);
                            this.arm_spring_folder(spring_dir2.clone(), window, cx);
                        } else if this.spring_target.as_ref() == Some(&spring_dir2) {
                            this.clear_spring();
                        }
                    }))
                })
                .on_drop(cx.listener(move |this, d: &DraggedFiles, window, cx| {
                    cx.stop_propagation();
                    let preview_only = this.is_alt_preview_drop(window);
                    this.pending_collapse = None;
                    this.clear_spring();
                    this.spring_back = None;
                    this.clear_ghost_drop(cx);
                    clear_drag_hint(cx);
                    if preview_only {
                        return;
                    }
                    drop_files(d.paths.to_vec(), drop_dir.clone(), window, cx);
                }))
                .on_drop(cx.listener(move |this, d: &ExternalPaths, window, cx| {
                    cx.stop_propagation();
                    let preview_only = this.is_alt_preview_drop(window);
                    this.pending_collapse = None;
                    this.clear_spring();
                    this.spring_back = None;
                    this.clear_ghost_drop(cx);
                    if preview_only {
                        return;
                    }
                    drop_files(d.paths().to_vec(), ext_dir.clone(), window, cx);
                }))
        })
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.clear_hover_card(cx);
                this.focus(window, cx);
                if !this.is_selected(row) {
                    this.set_cursor(row, false, cx);
                }
            }),
        )
        // Explorer opens the menu on release.
        .on_mouse_up(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseUpEvent, window, cx| {
                cx.stop_propagation();
                this.clear_hover_card(cx);
                this.show_context_menu(false, ev.modifiers.shift, window, cx);
            }),
        )
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            if *hovered {
                this.hovered_row = Some(row);
                this.schedule_read_ahead(Some(row), cx);
                this.warm_menu(row, cx);
            } else {
                if this.hovered_row == Some(row) {
                    this.hovered_row = None;
                }
                this.cancel_read_ahead_for(&hover_path);
                if this.hover_card.as_ref().is_some_and(|h| h.row == row) {
                    this.clear_hover_card(cx);
                }
            }
        }))
        .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
            if this.band.is_some() || this.timeline.scrubbing {
                return;
            }
            if this.resizing.is_none() {
                cx.stop_propagation();
            }
            this.hovered_row = Some(row);
            this.schedule_hover_card(row, ev.position, cx);
        }))
    }
}
