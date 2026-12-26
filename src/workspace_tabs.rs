//! Tab strip rendering, tab context menus and tab drag-and-drop for Workspace.

use super::*;

/// A tab being dragged (reorder, or out of the window into a new one).
#[derive(Clone)]
pub(super) struct DraggedTab {
    pub(super) ix: usize,
    pub(super) title: SharedString,
    /// Tab that was active before `on_mouse_down` activated `ix`.
    pub(crate) prev_active: usize,
}

/// Edge of the main pane area where a dragged tab splits the active pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TabDropEdge {
    Left,
    Right,
    Top,
    Bottom,
}

const TAB_DROP_EDGE_SHARE: f32 = 0.22;

/// Which edge band (outer 22%) contains `pos` inside `bounds`; `None` in the
/// center 56%, or outside the bounds. Corners pick the nearest edge.
pub(crate) fn tab_drop_edge(pos: Point<Pixels>, bounds: Bounds<Pixels>) -> Option<TabDropEdge> {
    let x = f32::from(pos.x) - f32::from(bounds.origin.x);
    let y = f32::from(pos.y) - f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 0. || h <= 0. || x < 0. || y < 0. || x > w || y > h {
        return None;
    }
    let candidates = [
        (TabDropEdge::Left, x, w * TAB_DROP_EDGE_SHARE),
        (TabDropEdge::Right, w - x, w * TAB_DROP_EDGE_SHARE),
        (TabDropEdge::Top, y, h * TAB_DROP_EDGE_SHARE),
        (TabDropEdge::Bottom, h - y, h * TAB_DROP_EDGE_SHARE),
    ];
    let mut best: Option<(TabDropEdge, f32)> = None;
    for (edge, distance, threshold) in candidates {
        if distance <= threshold && best.is_none_or(|(_, best_distance)| distance < best_distance) {
            best = Some((edge, distance));
        }
    }
    best.map(|(edge, _)| edge)
}

/// The tab context menu and where it is anchored.
pub(super) struct TabMenu {
    pub(super) menu: Entity<PopupMenu>,
    pub(super) pos: Point<Pixels>,
    _sub: Subscription,
}

impl Workspace {
    /// Moves a tab into a window of its own and closes it here. A window's
    /// only tab is copied instead (closing it would leave this one empty).
    pub(super) fn move_tab_to_new_window(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let spec = if self.per_pane {
            let side = self.active_side();
            let list = &self.side_tabs[side];
            let at = self.side_active[side];
            if at >= list.len() {
                return;
            }
            let spec = TabSpec::folder(list[at].read(cx).path.clone());
            if list.len() > 1 {
                self.close_side_tab(side, at, window, cx);
            }
            spec
        } else {
            if ix >= self.tabs.len() {
                return;
            }
            let spec = TabSpec::of_tab(&self.tabs[ix], cx);
            if self.tabs.len() > 1 {
                self.close_tab(ix, window, cx);
            }
            spec
        };
        open_window_tabs(vec![spec], cx);
    }

    /// Drops tab `from` onto the place of tab `to`.
    fn reorder_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        self.tab_drop_indicator = None;
        let len = self.tabs.len();
        if self.per_pane || from == to || from >= len || to >= len {
            cx.notify();
            return;
        }
        let active = self.tabs[self.active].layout.first().entity_id();
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = self.tabs.iter().position(|t| t.layout.first().entity_id() == active).unwrap_or(0);
        self.schedule_save(cx);
        cx.notify();
    }

    pub(super) fn open_tab_menu(&mut self, ix: usize, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let ws = cx.weak_entity();
        let is_pinned = self.tabs.get(ix).is_some_and(|t| t.pinned);
        let several = self.tabs.len() > 1 && !is_pinned;
        let can_move_left = !self.per_pane && ix > 0;
        let can_move_right = !self.per_pane && ix + 1 < self.tabs.len();
        let has_right = !self.per_pane && self.tabs.iter().skip(ix + 1).any(|t| !t.pinned);
        let can_close_others = !self.per_pane && self.tabs.iter().enumerate().any(|(i, t)| i != ix && !t.pinned);
        let has_dups = !self.per_pane && self.has_duplicate_tabs(cx);
        let has_closed = !self.closed_tabs.is_empty();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let (pin, ren, move_l, move_r, dup, to_window, close, close_others, close_right, close_dups, reopen) = (
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
                ws.clone(),
            );
            menu.min_w(crate::ui::s(220.))
                .item(
                    PopupMenuItem::new(if is_pinned { tr("Открепить вкладку") } else { tr("Закрепить вкладку") })
                        .on_click(move |_, _, cx| {
                            let _ = pin.update(cx, |this, cx| this.toggle_pin_tab(ix, cx));
                        }),
                )
                .item(PopupMenuItem::new(tr("Переименовать вкладку…")).on_click(move |_, window, cx| {
                    let _ = ren.update(cx, |this, cx| this.rename_tab_dialog(ix, window, cx));
                }))
                .item(
                    PopupMenuItem::new(tr("Переместить влево"))
                        .disabled(!can_move_left)
                        .on_click(move |_, _, cx| {
                            let _ = move_l.update(cx, |this, cx| this.reorder_tab(ix, ix.saturating_sub(1), cx));
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("Переместить вправо"))
                        .disabled(!can_move_right)
                        .on_click(move |_, _, cx| {
                            let _ = move_r.update(cx, |this, cx| this.reorder_tab(ix, ix + 1, cx));
                        }),
                )
                .separator()
                .item(PopupMenuItem::new(tr("Дублировать вкладку")).on_click(move |_, window, cx| {
                    let _ = dup.update(cx, |this, cx| this.duplicate_tab(ix, window, cx));
                }))
                .item(PopupMenuItem::new(tr("В новом окне")).on_click(move |_, window, cx| {
                    let _ = to_window.update(cx, |this, cx| this.move_tab_to_new_window(ix, window, cx));
                }))
                .separator()
                .item(PopupMenuItem::new(tr("Закрыть вкладку")).disabled(!several).on_click(move |_, window, cx| {
                    let _ = close.update(cx, |this, cx| this.close_tab(ix, window, cx));
                }))
                .item(
                    PopupMenuItem::new(tr("Закрыть другие вкладки"))
                        .disabled(!can_close_others)
                        .on_click(move |_, window, cx| {
                            let _ = close_others.update(cx, |this, cx| this.close_other_tabs(ix, window, cx));
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("Закрыть вкладки справа"))
                        .disabled(!has_right)
                        .on_click(move |_, window, cx| {
                            let _ = close_right.update(cx, |this, cx| this.close_tabs_right(ix, window, cx));
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("Закрыть дубликаты вкладок"))
                        .disabled(!has_dups)
                        .on_click(move |_, window, cx| {
                            let _ = close_dups.update(cx, |this, cx| this.close_duplicate_tabs(window, cx));
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(tr("Вернуть закрытую вкладку"))
                        .disabled(!has_closed)
                        .on_click(move |_, window, cx| {
                            let _ = reopen.update(cx, |this, cx| this.on_reopen_tab(&ReopenTab, window, cx));
                        }),
                )
        });
        let sub = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.tab_menu = None;
            this.focus_active(window, cx);
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.tab_menu = Some(TabMenu { menu, pos: at, _sub: sub });
        cx.notify();
    }

    fn open_side_tab_menu(&mut self, side: usize, ix: usize, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let ws = cx.weak_entity();
        let len = self.side_tabs[side].len();
        let several = len > 1;
        let has_right = ix + 1 < len;
        let has_closed = !self.closed_tabs.is_empty();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let (dup, close, close_others, close_right, reopen) =
                (ws.clone(), ws.clone(), ws.clone(), ws.clone(), ws.clone());
            menu.min_w(crate::ui::s(220.))
                .item(PopupMenuItem::new(tr("Дублировать вкладку")).on_click(move |_, window, cx| {
                    let _ = dup.update(cx, |this, cx| {
                        if let Some(p) = this.side_tabs[side].get(ix) {
                            let path = p.read(cx).path.clone();
                            let pane = this.new_pane(path, window, cx);
                            this.side_tabs[side].push(pane);
                            this.side_active[side] = this.side_tabs[side].len() - 1;
                            this.sync_sides();
                            this.activate(0, window, cx);
                        }
                    });
                }))
                .separator()
                .item(PopupMenuItem::new(tr("Закрыть вкладку")).disabled(!several).on_click(move |_, window, cx| {
                    let _ = close.update(cx, |this, cx| this.close_side_tab(side, ix, window, cx));
                }))
                .item(
                    PopupMenuItem::new(tr("Закрыть другие вкладки"))
                        .disabled(!several)
                        .on_click(move |_, window, cx| {
                            let _ = close_others.update(cx, |this, cx| {
                                if this.side_tabs[side].len() <= 1 || ix >= this.side_tabs[side].len() {
                                    return;
                                }
                                for i in (0..this.side_tabs[side].len()).rev() {
                                    if i != ix {
                                        let removed = this.side_tabs[side].remove(i);
                                        this.push_closed_tab(TabSpec {
                                            left: removed.read(cx).path.clone(),
                                            ..TabSpec::default()
                                        });
                                    }
                                }
                                this.side_active[side] = 0;
                                this.forget_closed_panes();
                                this.sync_sides();
                                this.activate(0, window, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("Закрыть вкладки справа"))
                        .disabled(!has_right)
                        .on_click(move |_, window, cx| {
                            let _ = close_right.update(cx, |this, cx| {
                                while this.side_tabs[side].len() > ix + 1 {
                                    let removed = this.side_tabs[side].pop().unwrap();
                                    this.push_closed_tab(TabSpec {
                                        left: removed.read(cx).path.clone(),
                                        ..TabSpec::default()
                                    });
                                }
                                this.side_active[side] = this.side_active[side].min(this.side_tabs[side].len().saturating_sub(1));
                                this.forget_closed_panes();
                                this.sync_sides();
                                this.activate(0, window, cx);
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(tr("Вернуть закрытую вкладку"))
                        .disabled(!has_closed)
                        .on_click(move |_, window, cx| {
                            let _ = reopen.update(cx, |this, cx| this.on_reopen_tab(&ReopenTab, window, cx));
                        }),
                )
        });
        let sub = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.tab_menu = None;
            this.focus_active(window, cx);
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.tab_menu = Some(TabMenu { menu, pos: at, _sub: sub });
        cx.notify();
    }

    pub(super) fn toggle_pin_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.per_pane || ix >= self.tabs.len() {
            return;
        }
        let now_pinned = !self.tabs[ix].pinned;
        self.tabs[ix].pinned = now_pinned;
        let active_id = self.tabs.get(self.active).map(|t| t.layout.first().entity_id());
        let tab = self.tabs.remove(ix);
        let pinned_count = self.tabs.iter().filter(|t| t.pinned).count();
        let target = if now_pinned { pinned_count } else { pinned_count };
        self.tabs.insert(target, tab);
        if let Some(id) = active_id
            && let Some(pos) = self.tabs.iter().position(|t| t.layout.first().entity_id() == id)
        {
            self.active = pos;
        }
        self.schedule_save(cx);
        cx.notify();
    }

    pub(super) fn rename_tab_dialog(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else { return };
        let initial = tab.custom_title.clone().unwrap_or_else(|| tab.display_title(cx));
        let ws = cx.weak_entity();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial).placeholder(tr("Оставьте пустым для имени папки")));
        let input_focus = input.clone();
        let first_render = Cell::new(true);
        window.open_centered(cx, move |d, window, cx| {
            let ws_ok = ws.clone();
            let input_ok = input.clone();
            let input_enter = input.clone();
            let ws_enter = ws.clone();
            let ws_dialog = ws.clone();
            let input_dialog = input.clone();
            if first_render.replace(false) {
                input_focus.update(cx, |s, cx| s.focus(window, cx));
            }
            d.title(tr("Переименовать вкладку"))
                .w(crate::ui::s(400.))
                .on_ok(move |_, w, cx| {
                    let raw = input_dialog.read(cx).value().trim().to_string();
                    let title = tab_custom_title(&raw);
                    let _ = ws_dialog.update(cx, |this, cx| {
                        if let Some(t) = this.tabs.get_mut(ix) {
                            t.custom_title = title;
                            this.schedule_save(cx);
                            cx.notify();
                        }
                    });
                    w.close_dialog(cx);
                    false
                })
                .child(
                    v_flex()
                        .gap_2()
                        .child(Input::new(&input))
                        .on_key_down(move |ev, w, cx| {
                            if ev.keystroke.key == "enter" {
                                let raw = input_enter.read(cx).value().trim().to_string();
                                let title = tab_custom_title(&raw);
                                let _ = ws_enter.update(cx, |this, cx| {
                                    if let Some(t) = this.tabs.get_mut(ix) {
                                        t.custom_title = title;
                                        this.schedule_save(cx);
                                        cx.notify();
                                    }
                                });
                                w.close_dialog(cx);
                                cx.stop_propagation();
                            }
                        }),
                )
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("tab-ren-cancel")
                                .label(tr("Отмена"))
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("tab-ren-ok")
                                .primary()
                                .label(tr("Сохранить"))
                                .on_click(move |_, w, cx| {
                                    let raw = input_ok.read(cx).value().trim().to_string();
                                    let title = tab_custom_title(&raw);
                                    let _ = ws_ok.update(cx, |this, cx| {
                                        if let Some(t) = this.tabs.get_mut(ix) {
                                            t.custom_title = title;
                                            this.schedule_save(cx);
                                            cx.notify();
                                        }
                                    });
                                    w.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    pub(super) fn open_tab_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open_items: Vec<(usize, String, String, bool)> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, t)| {
                let title = t.display_title(cx);
                let path = t.active().read(cx).path.to_string_lossy().into_owned();
                (ix, title, path, t.pinned)
            })
            .collect();
        let closed_items: Vec<(usize, String, String)> = self
            .closed_tabs
            .iter()
            .enumerate()
            .rev()
            .map(|(ix, spec)| {
                let title = spec
                    .custom_title
                    .clone()
                    .unwrap_or_else(|| fs::display_name(&spec.left));
                let path = spec.left.to_string_lossy().into_owned();
                (ix, title, path)
            })
            .collect();
        let ws = cx.weak_entity();
        let view = cx.new(|cx| TabSearchView::new(open_items, closed_items, ws, window, cx));
        let input = view.read(cx).input.clone();
        let first_render = Cell::new(true);
        window.open_centered(cx, move |d, window, cx| {
            if first_render.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            let view_ok = view.clone();
            d.title(tr("Поиск по вкладкам"))
                .w(crate::ui::s(480.))
                .child(view.clone())
                .on_ok(move |_, window, cx| {
                    let _ = view_ok.update(cx, |v, cx| {
                        v.accept_top(window, cx);
                    });
                    false
                })
        });
    }

    pub(super) fn duplicate_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else { return };
        if self.per_pane {
            let path = tab.active().read(cx).path.clone();
            self.add_tab(path, window, cx);
        } else {
            let spec = TabSpec::of_tab(tab, cx);
            self.open_spec(spec, window, cx);
        }
    }

    fn close_other_tabs(&mut self, keep: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane || self.tabs.len() <= 1 || keep >= self.tabs.len() {
            return;
        }
        let keep_id = self.tabs[keep].layout.first().entity_id();
        for i in (0..self.tabs.len()).rev() {
            if i != keep && !self.tabs[i].pinned {
                let removed = self.tabs.remove(i);
                self.push_closed_tab(TabSpec::of_tab(&removed, cx));
            }
        }
        self.forget_closed_panes();
        let next = self.tabs.iter().position(|t| t.layout.first().entity_id() == keep_id).unwrap_or(0);
        self.activate(next, window, cx);
    }

    fn close_tabs_right(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane || ix + 1 >= self.tabs.len() {
            return;
        }
        for i in (ix + 1..self.tabs.len()).rev() {
            if !self.tabs[i].pinned {
                let removed = self.tabs.remove(i);
                self.push_closed_tab(TabSpec::of_tab(&removed, cx));
            }
        }
        self.forget_closed_panes();
        let next = self.active.min(self.tabs.len().saturating_sub(1));
        self.activate(next, window, cx);
    }

    fn has_duplicate_tabs(&self, cx: &App) -> bool {
        let mut seen = std::collections::HashSet::new();
        for (i, t) in self.tabs.iter().enumerate() {
            let p = t.active().read(cx).path.clone();
            if !seen.insert(p) && !t.pinned && i != self.active {
                return true;
            }
        }
        false
    }

    pub(super) fn close_duplicate_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.per_pane || self.tabs.len() <= 1 {
            return;
        }
        let active_id = self.tabs[self.active].layout.first().entity_id();
        let mut seen = std::collections::HashSet::new();
        let mut keep = vec![true; self.tabs.len()];
        // Pinned tabs and the active tab always stay; among unpinned duplicates keep the first.
        for (i, t) in self.tabs.iter().enumerate() {
            let p = t.active().read(cx).path.clone();
            if t.pinned || i == self.active {
                seen.insert(p);
            }
        }
        for (i, t) in self.tabs.iter().enumerate() {
            if t.pinned || i == self.active {
                continue;
            }
            let p = t.active().read(cx).path.clone();
            if !seen.insert(p) {
                keep[i] = false;
            }
        }
        for i in (0..self.tabs.len()).rev() {
            if !keep[i] {
                let removed = self.tabs.remove(i);
                self.push_closed_tab(TabSpec::of_tab(&removed, cx));
            }
        }
        self.forget_closed_panes();
        let next = self.tabs.iter().position(|t| t.layout.first().entity_id() == active_id).unwrap_or(0);
        self.activate(next, window, cx);
    }

    fn drop_tab_into_split(
        &mut self,
        dragged_ix: usize,
        axis: folderfox_core::split_tree::SplitAxis,
        first_side: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.per_pane || dragged_ix >= self.tabs.len() {
            return;
        }
        let path = self.tabs[dragged_ix].active().read(cx).path.clone();
        let should_close = dragged_ix != self.active && self.tabs.len() > 1 && !self.tabs[dragged_ix].pinned;
        if self.split_active_pane(axis, path, first_side, window, cx)
            && should_close
            && dragged_ix < self.tabs.len()
        {
            let active_id = self.tabs[self.active].layout.first().entity_id();
            let removed = self.tabs.remove(dragged_ix);
            self.push_closed_tab(TabSpec::of_tab(&removed, cx));
            self.forget_closed_panes();
            let next = self.tabs.iter().position(|t| t.layout.first().entity_id() == active_id).unwrap_or(0);
            self.active = next;
            self.activate(next, window, cx);
        }
        cx.notify();
    }

    /// Splits the tab that was active before the press (or the active/only
    /// tab when dragging it itself) along the edge where tab `dragged_ix` was
    /// dropped and shows the dragged tab's folder in the new pane. A different
    /// source tab is closed afterwards; dropping the active/only tab keeps it.
    pub(super) fn drop_tab_to_split(
        &mut self,
        dragged_ix: usize,
        prev_active: usize,
        edge: TabDropEdge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab_split_drop = None;
        self.tab_drop_indicator = None;
        self.tab_drag = None;
        self.tab_press_prev_active = None;
        if self.per_pane || dragged_ix >= self.tabs.len() {
            cx.notify();
            return;
        }
        use folderfox_core::split_tree::SplitAxis;
        let (axis, first_side) = match edge {
            TabDropEdge::Left => (SplitAxis::Horizontal, true),
            TabDropEdge::Right => (SplitAxis::Horizontal, false),
            TabDropEdge::Top => (SplitAxis::Vertical, true),
            TabDropEdge::Bottom => (SplitAxis::Vertical, false),
        };
        // Pressing an inactive tab activates it first, so `self.active` is the
        // dragged tab by the time the drag lands. Split the tab that was active
        // before the press instead, then close the source tab.
        if self.tabs.len() > 1
            && prev_active < self.tabs.len()
            && prev_active != dragged_ix
            && self.active != prev_active
        {
            self.activate(prev_active, window, cx);
        }
        self.drop_tab_into_split(dragged_ix, axis, first_side, window, cx);
    }

    pub(super) fn arm_spring_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.spring_tab == Some(ix) {
            return;
        }
        self.spring_tab = Some(ix);
        self.spring_crumb = None;
        self.spring_side = None;
        self.spring_tree = None;
        self._spring_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if cx.has_active_drag() && this.spring_tab == Some(ix) && ix < this.tabs.len() {
                    this.spring_tab = None;
                    this._spring_task = None;
                    this.close_overlays(cx);
                    this.activate(ix, window, cx);
                } else if this.spring_tab == Some(ix) {
                    this.spring_tab = None;
                    this._spring_task = None;
                }
            });
        }));
    }

    pub(super) fn render_tabs(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        prof_scope!("tabs render");
        let _part = crate::perf::part("tabs");
        let theme = cx.theme();
        let design = crate::design::resolve::ResolvedDesign::get(cx);
        let tab_style = design.tab_style;
        let ui_tab_style = crate::settings::General::get(cx).ui.tab_style;
        let underlined = tab_style == crate::design::style::DesignTabStyle::Underline;
        let pill_design = tab_style == crate::design::style::DesignTabStyle::Pill;
        // "browser": the active tab is a rounded sheet grown out of the toolbar
        // below it; "pills": capsules centred in the title bar. The resolved
        // design can replace either look with Underline or Pill tabs.
        let pills = pill_design
            || (tab_style == crate::design::style::DesignTabStyle::Attached && ui_tab_style == "pills");
        let browser = !pills && !underlined;
        let (hover_bg, border, fg, muted, primary, toolbar_bg, raised) = (
            theme.list_hover,
            design.border_color(theme.border),
            theme.foreground,
            theme.muted_foreground,
            theme.primary,
            theme.background,
            theme.secondary,
        );
        let chrome = chrome_bg(toolbar_bg);
        let sheet = crate::glass::tab(cx);
        let gapped = pills || underlined;
        let layout = tab_strip_layout(window.viewport_size().width, self.tabs.len(), gapped);
        let tab_w = layout.tab;
        let compact_tab = tab_w < crate::ui::s(152.);
        let position = (self.active, self.tabs.len(), layout);
        if self.tab_position.replace(Some(position)) != Some(position) {
            // Browser tabs alternate with a separator. Pills and underline tabs use a flex gap.
            self.tabs_scroll
                .scroll_to_item(if gapped { self.active } else { self.active * 2 });
        }
        // The settings page opens inside the current tab, so it stays marked.
        let active_ix = Some(self.active);
        let ws_handle = cx.entity().downgrade();
        let mut row = h_flex()
            .id("tabs")
            .min_w_0()
            .max_w(layout.row)
            .h_full()
            .when(pills, |d| d.items_center().gap_1())
            .when(underlined, |d| d.items_end().gap_1())
            .when(browser, |d| d.items_end())
            .px_1()
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(&self.tabs_scroll)
            .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
                let delta = ev.delta.pixel_delta(crate::ui::s(24.));
                // Vertical wheel over the tab strip scrolls it sideways;
                // horizontal trackpad movement is left to the scroller.
                if f32::from(delta.x) != 0. {
                    return;
                }
                let dy = f32::from(delta.y);
                if dy == 0. {
                    return;
                }
                // A wheel notch advances one tab. Preserve subpixel deltas
                // from touchpads and high-resolution scrolling devices.
                let dy = if ev.delta.precise() {
                    dy
                } else {
                    dy.signum() * f32::from(tab_w + if gapped { crate::ui::s(4.) } else { px(1.) })
                };
                let off = this.tabs_scroll.offset();
                let max = f32::from(this.tabs_scroll.max_offset().x).max(0.);
                let next = (f32::from(off.x) + dy).clamp(-max, 0.);
                if next != f32::from(off.x) {
                    this.tabs_scroll.set_offset(point(px(next), off.y));
                    cx.notify();
                }
                cx.stop_propagation();
            }));
        let base_titles: Vec<String> = self.tabs.iter().map(|t| t.display_title(cx)).collect();
        let disambig_paths: Vec<Option<PathBuf>> = self.tabs.iter().map(|t| t.disambiguation_path(cx)).collect();
        let disambig_refs: Vec<Option<&Path>> = disambig_paths.iter().map(|p| p.as_deref()).collect();
        let resolved_titles = split::disambiguated_tab_titles(&disambig_refs, &base_titles);

        for (ix, tab) in self.tabs.iter().enumerate() {
            let active = Some(ix) == active_ix;
            // A hairline between two inactive browser tabs.
            if browser && ix > 0 && !active && Some(ix - 1) != active_ix {
                row = row.child(div().self_center().w(px(1.)).h(crate::ui::s(14.)).flex_shrink_0().bg(border));
            } else if browser && ix > 0 {
                row = row.child(div().w(px(1.)).flex_shrink_0());
            }
            // Two panes: both names, left first, whichever side is active,
            // so the tab keeps its name while Tab moves between them.
            let (title_prefix, title_leaf) = resolved_titles
                .get(ix)
                .cloned()
                .unwrap_or_else(|| (None, tab.display_title(cx)));
            let title = match &title_prefix {
                Some(prefix) => format!("{prefix}{title_leaf}"),
                None => title_leaf.clone(),
            };
            let is_pinned = tab.pinned;
            let is_search_tab = tab.active().read(cx).is_search();
            let tab_path = tab.active().read(cx).path.clone();
            let tab_loc = tab.active().read(cx).location().clone();
            let dragged = DraggedTab {
                ix,
                title: title.clone().into(),
                prev_active: self.tab_press_prev_active.unwrap_or(self.active),
            };
            let hover_path = tab_path.clone();
            let hover_title = title.clone();
            let (drop_p1, drop_p2, hint_tab_p) = (tab_path.clone(), tab_path.clone(), tab_path);
            let drop_bg = primary.opacity(0.22);
            let drop_side = cx
                .has_active_drag()
                .then_some(self.tab_drop_indicator)
                .flatten()
                .filter(|(i, _)| *i == ix)
                .map(|(_, after)| after);
            row = row.child(
                h_flex()
                    .id(("tab", ix))
                    .debug_selector(move || format!("tab-{ix}"))
                    .group("tab")
                    .relative()
                    // Block window dragging (HTCAPTION) while letting the
                    // parent strip receive wheel events over a tab.
                    .block_mouse_except_scroll()
                    .flex_shrink_0()
                    .when(compact_tab, |d| d.pl_2().pr_1())
                    .when(!compact_tab, |d| d.pl_3().pr_1p5())
                    .w(tab_w)
                    .map(|d| {
                        if pill_design {
                            d.h(crate::ui::s(28.))
                                .rounded_full()
                                .border_1()
                                .border_color(if active { border } else { transparent_black() })
                                .bg(if active { raised } else { transparent_black() })
                        } else if pills {
                            d.h(crate::ui::s(28.))
                                .rounded_lg()
                                .border_1()
                                .border_color(if active { border } else { transparent_black() })
                                .bg(if active { raised } else { transparent_black() })
                        } else if underlined {
                            d.h(crate::ui::s(32.))
                                .relative()
                                .border_b_2()
                                .border_color(if active { primary } else { transparent_black() })
                        } else {
                            d.h(crate::ui::s(32.))
                                .relative()
                                .rounded_tl(px(design.radius))
                                .rounded_tr(px(design.radius))
                                .bg(if active { sheet.unwrap_or(toolbar_bg) } else { transparent_black() })
                                // Inverted corners: the sheet flows into the toolbar.
                                // (Glass has nothing to cover the strip with.)
                                .when(active && sheet.is_none() && design.radius > 0., |d| {
                                    let r = px(design.radius);
                                    let corner = |left: bool| {
                                        div()
                                            .absolute()
                                            .bottom_0()
                                            .size(r)
                                            .when(left, |d| d.left(-r))
                                            .when(!left, |d| d.right(-r))
                                            .bg(toolbar_bg)
                                            .child(
                                                div()
                                                    .size_full()
                                                    .bg(chrome)
                                                    .when(left, |d| d.rounded_br(r))
                                                    .when(!left, |d| d.rounded_bl(r)),
                                            )
                                    };
                                    d.child(corner(true)).child(corner(false))
                                })
                        }
                    })
                    .when(compact_tab, |d| d.gap_1())
                    .when(!compact_tab, |d| d.gap_2())
                    .items_center()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(if active { fg } else { muted })
                    .when(!active, |d| {
                        let prefetch_path = hover_path.clone();
                        let tip_ws = ws_handle.clone();
                        let tip_path = hover_path;
                        let tip_title = hover_title;
                        d.hover(move |s| s.bg(hover_bg.opacity(0.6)).text_color(fg))
                            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                                if *over {
                                    this.prefetch_folder_summary(prefetch_path.clone(), cx);
                                }
                            }))
                            .tooltip(move |window, cx| {
                                let summary = tip_ws
                                    .upgrade()
                                    .and_then(|ws| ws.read(cx).hover_summaries.get(&tip_path).cloned());
                                hover_card_view(tip_path.clone(), tip_title.clone(), summary, window, cx)
                            })
                    })
                    .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(drop_bg).border_color(primary))
                    .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg).border_color(primary))
                    .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                        let inside = ev.bounds.contains(&ev.event.position);
                        let mods = window.modifiers();
                        let paths = ev.drag(cx).paths.clone();
                        pane::update_drag_hint(&paths, &hint_tab_p, inside, mods.shift, mods.control, cx);
                        if !active && inside {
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
                        pane::clear_drag_hint(cx);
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
                            // Remember which tab was open before the press activates `ix`.
                            this.tab_press_prev_active = Some(this.active);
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
                    .on_drag(dragged, |d, _, _, cx| {
                        let preview = pane::DragPreview::new(
                            d.title.clone(),
                            false,
                            pane::DragVisual::Icon(Lucide::Folder),
                            cx,
                        );
                        cx.new(move |_| preview)
                    })
                    .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedTab>, _, cx| {
                        let over_tab = ev.bounds.contains(&ev.event.position);
                        if over_tab && this.tab_split_drop.take().is_some() {
                            cx.notify();
                        }
                        let from = ev.drag(cx).ix;
                        if over_tab && from != ix {
                            let after = from < ix;
                            if this.tab_drop_indicator != Some((ix, after)) {
                                this.tab_drop_indicator = Some((ix, after));
                                cx.notify();
                            }
                        } else if this.tab_drop_indicator.is_some_and(|(i, _)| i == ix) {
                            this.tab_drop_indicator = None;
                            cx.notify();
                        }
                    }))
                    .on_drop(cx.listener(move |this, d: &DraggedTab, _, cx| this.reorder_tab(d.ix, ix, cx)))
                    .when_some(drop_side, |d, after| {
                        d.child(
                            div()
                                .absolute()
                                .top(crate::ui::s(4.))
                                .bottom(crate::ui::s(4.))
                                .w(px(2.))
                                .rounded_full()
                                .bg(primary)
                                .when(!after, |d| d.left_0())
                                .when(after, |d| d.right_0()),
                        )
                    })
                    .child(if is_search_tab {
                        Icon::new(Lucide::Search).size_3p5().text_color(if active { primary } else { muted })
                    } else {
                        match tab_loc {
                            crate::location::Location::Downloads => {
                                Icon::new(Lucide::Download).size_3p5().text_color(if active { primary } else { muted })
                            }
                            crate::location::Location::DiskUsage(_) => {
                                Icon::new(Lucide::ChartPie).size_3p5().text_color(if active { primary } else { muted })
                            }
                            crate::location::Location::Git(_) => {
                                Icon::new(Lucide::GitBranch).size_3p5().text_color(if active { primary } else { muted })
                            }
                            crate::location::Location::Home => {
                                Icon::new(Lucide::House).size_3p5().text_color(if active { primary } else { muted })
                            }
                            _ => Icon::new(IconName::Folder).size_3p5().text_color(if active { primary } else { muted }),
                        }
                    })
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .when_some(title_prefix, |d, prefix| {
                                d.child(div().flex_shrink_0().text_color(muted).child(prefix))
                            })
                            .child(div().flex_1().min_w_0().truncate().child(title_leaf)),
                    )
                    .when_some(self.hop_hint_for(&HopTarget::Tab(ix)), |d, code| {
                        d.child(hop_badge(&code, cx))
                    })
                    .when(is_pinned, |d| {
                        d.child(Icon::new(Lucide::Pin).size_3().text_color(if active { primary } else { muted }))
                    })
                    .when(!is_pinned, |d| {
                        d.child(
                            h_flex()
                                .id(("close-tab", ix))
                                .role(Role::Button)
                                .aria_label(tr("Закрыть вкладку"))
                                .when(!active, |d| d.opacity(0.).group_hover("tab", |s| s.opacity(1.)))
                                .size(crate::ui::s(18.))
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .rounded_sm()
                                .cursor_pointer()
                                .text_color(muted)
                                .hover(move |s| s.bg(hover_bg).text_color(fg))
                                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(tr("Закрыть вкладку")).build(window, cx))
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
                    })
                    .with_animation(
                        ("tab-in", tab.layout.first().entity_id()),
                        Animation::new(crate::motion::SLOW).with_easing(crate::motion::ease),
                        move |d, t| {
                            if t >= 1. {
                                return d;
                            }
                            // A tab revealed on the first frame must already
                            // occupy its full width in a scrolling strip.
                            d.when(!layout.overflow, |d| d.w(tab_w * t)).opacity(t)
                        },
                    ),
            );
        }
        let add = h_flex()
            .id("new-tab")
            .role(Role::Button)
            .aria_label(tr("Новая вкладка"))
            .occlude()
            .size(crate::ui::s(24.))
            .flex_shrink_0()
            // Browser tabs (32 px scaled) sit on the bottom edge: centre the
            // button on them, not on the bottom of the row.
            .when(browser, |d| d.mb(crate::ui::s(4.)))
            .when(!browser, |d| d.self_center())
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .text_color(muted)
            .hover(move |s| s.bg(hover_bg).text_color(fg))
            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new(tr("Новая вкладка")).build(window, cx))
            .child(Icon::new(IconName::Plus).size_3p5())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    window.prevent_default();
                    this.close_overlays(cx);
                    this.on_new_tab(&NewTab, window, cx);
                }),
            );
        h_flex()
            .h_full()
            .min_w_0()
            .items_end()
            .child(row)
            .child(add)
            .when(layout.overflow, |d| {
                d.child(
                    div()
                        .occlude()
                        .flex_shrink_0()
                        .when(browser, |d| d.mb(crate::ui::s(4.)))
                        .when(!browser, |d| d.self_center())
                        .child(
                            Button::new("tab-overflow")
                                .ghost()
                                .small()
                                .icon(IconName::ChevronDown)
                                .named_tooltip(tr("Поиск по вкладкам"))
                                .on_click(cx.listener(|this, _, w, cx| this.open_tab_search(w, cx))),
                        ),
                )
            })
    }

    pub(super) fn wrap_tab_split_drop_zones(&self, content: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        if self.per_pane {
            return content;
        }
        let primary = cx.theme().primary;
        let center_box = self.center_box.clone();
        let mut container = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .debug_selector(|| "tab-split-area".into())
            .child(canvas(move |b, _, _| center_box.set(b), |_, _, _, _| {}).absolute().size_full())
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<DraggedTab>, _, cx| {
                if !cx.has_active_drag() || ev.event.pressed_button != Some(MouseButton::Left) {
                    if this.tab_split_drop.take().is_some() {
                        cx.notify();
                    }
                    return;
                }
                let next = tab_drop_edge(ev.event.position, ev.bounds);
                if this.tab_split_drop != next {
                    this.tab_split_drop = next;
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(|this, d: &DraggedTab, window, cx| {
                let Some(edge) = this
                    .tab_split_drop
                    .take()
                    .or_else(|| tab_drop_edge(window.mouse_position(), this.center_box.get()))
                else {
                    return;
                };
                cx.stop_propagation();
                this.drop_tab_to_split(d.ix, d.prev_active, edge, window, cx);
            }))
            .child(content);
        if cx.has_active_drag() && let Some(edge) = self.tab_split_drop {
            let overlay = match edge {
                TabDropEdge::Left => div().left_0().top_0().bottom_0().w(relative(0.5)),
                TabDropEdge::Right => div().right_0().top_0().bottom_0().w(relative(0.5)),
                TabDropEdge::Top => div().top_0().left_0().right_0().h(relative(0.5)),
                TabDropEdge::Bottom => div().bottom_0().left_0().right_0().h(relative(0.5)),
            };
            container = container.child(
                overlay
                    .absolute()
                    .bg(primary.opacity(0.14))
                    .border_2()
                    .border_color(primary)
                    .rounded_md(),
            );
        }
        container.into_any_element()
    }

    /// Per-pane tabs: the tab strip of one side.
    pub(super) fn render_side_tabs(&self, side: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let design = crate::design::resolve::ResolvedDesign::get(cx);
        let tab_style = design.tab_style;
        let (bar_bg, active_bg, hover_bg, border, fg, muted, primary, raised) = (
            crate::glass::title(theme.title_bar, cx),
            theme.accent,
            theme.list_hover,
            design.border_color(theme.border),
            theme.foreground,
            theme.muted_foreground,
            theme.primary,
            theme.secondary,
        );
        let mut row = h_flex()
            .id(("side-tabs", side))
            .w_full()
            .px_1p5()
            .py_1()
            .gap_1()
            .items_center()
            .bg(bar_bg)
            .border_b_1()
            .border_color(border)
            .overflow_x_scroll();
        let side_base_titles: Vec<String> = self.side_tabs[side].iter().map(|p| p.read(cx).title()).collect();
        let side_paths: Vec<Option<PathBuf>> = self.side_tabs[side]
            .iter()
            .map(|p| {
                let r = p.read(cx);
                (!r.is_search()).then(|| r.path.clone())
            })
            .collect();
        let side_refs: Vec<Option<&Path>> = side_paths.iter().map(|p| p.as_deref()).collect();
        let side_resolved = split::disambiguated_tab_titles(&side_refs, &side_base_titles);
        for (ix, _pane) in self.side_tabs[side].iter().enumerate() {
            let active = ix == self.side_active[side];
            let (title_prefix, title_leaf) = side_resolved
                .get(ix)
                .cloned()
                .unwrap_or_else(|| (None, side_base_titles.get(ix).cloned().unwrap_or_default()));
            row = row.child(
                h_flex()
                    .id(("side-tab", side * 1000 + ix))
                    .flex_shrink_0()
                    .h(crate::ui::s(24.))
                    .pl_2()
                    .pr_1()
                    .gap_1()
                    .items_center()
                    .max_w(crate::ui::s(180.))
                    .cursor_pointer()
                    .map(|d| match tab_style {
                        crate::design::style::DesignTabStyle::Underline => d
                            .border_b_2()
                            .border_color(if active { primary } else { transparent_black() }),
                        crate::design::style::DesignTabStyle::Pill => d
                            .rounded_full()
                            .border_1()
                            .border_color(if active { border } else { transparent_black() })
                            .bg(if active { raised } else { transparent_black() }),
                        crate::design::style::DesignTabStyle::Attached => d
                            .rounded_md()
                            .border_1()
                            .border_color(if active { border } else { transparent_black() })
                            .bg(if active { active_bg } else { transparent_black() }),
                    })
                    .text_xs()
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { fg } else { muted })
                    .when(!active, |d| d.hover(move |s| s.bg(hover_bg).text_color(fg)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.activate_side(side, ix, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_side_tab(side, ix, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                            this.open_side_tab_menu(side, ix, ev.position, window, cx);
                        }),
                    )
                    .child(
                        Icon::new(IconName::Folder)
                            .size_3()
                            .text_color(if active { primary } else { muted }),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .when_some(title_prefix, |d, prefix| {
                                d.child(div().flex_shrink_0().text_color(muted).child(prefix))
                            })
                            .child(div().flex_1().min_w_0().truncate().child(title_leaf)),
                    )
                    .when_some(
                        self.hop_hint_for(&HopTarget::SideTab { side, ix }),
                        |d, code| d.child(hop_badge(&code, cx)),
                    )
                    .child(
                        h_flex()
                            .id(("close-side-tab", side * 1000 + ix))
                            .role(Role::Button)
                            .aria_label(tr("Закрыть вкладку"))
                            .size(crate::ui::s(16.))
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
                                    this.close_side_tab(side, ix, window, cx);
                                }),
                            ),
                    ),
            );
        }
        row.child(
            Button::new(("side-new-tab", side))
                .ghost()
                .xsmall()
                .icon(IconName::Plus)
                .named_tooltip(tr("Новая вкладка"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_sides(side == 1);
                    this.on_new_tab(&NewTab, window, cx)
                })),
        )
        .into_any_element()
    }

    pub(super) fn on_drag_vertical_tabs(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((start_y, start)) = self.vertical_tabs_drag else { return };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.vertical_tabs_drag = None;
            cx.notify();
            return;
        }
        let sc = crate::ui::scale();
        let y = f32::from(ev.position.y);
        self.vertical_tabs_h = (start + (y - start_y) / sc).clamp(VERTICAL_TABS_MIN_H, VERTICAL_TABS_MAX_H);
        cx.notify()
    }

}

/// Custom tab title from the dialog field: whitespace-only means the
/// automatic title (no custom title).
pub(super) fn tab_custom_title(raw: &str) -> Option<String> {
    let val = raw.trim();
    (!val.is_empty()).then(|| val.to_string())
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct TabStripLayout {
    pub(super) row: Pixels,
    pub(super) tab: Pixels,
    pub(super) overflow: bool,
    pub(super) pills: bool,
}

/// Size a whole number of readable tabs beside the fixed window controls.
/// Keep Add (and Search when overflowing) outside the horizontal scroll area.
pub(super) fn tab_strip_layout(viewport_w: Pixels, count: usize, pills: bool) -> TabStripLayout {
    let gap = if pills { crate::ui::s(4.) } else { px(1.) };
    let padding = crate::ui::s(8.);
    let min = crate::ui::s(132.);
    let room = (viewport_w - px(148.) - crate::ui::s(32.)).max(px(0.));
    let slots = |width: Pixels| ((width - padding + gap) / (min + gap)).floor() as usize;
    let overflow = count > slots(room);
    let row = if overflow { (room - crate::ui::s(28.)).max(px(0.)) } else { room };
    let visible = count.min(slots(row)).max(1);
    let per_tab = (row - padding - gap * (visible - 1) as f32) / visible as f32;
    let tab = per_tab.max(min).min(crate::ui::s(220.));
    TabStripLayout { row, tab, overflow, pills }
}
