//! Session restore and capture, and named workspaces.

use super::*;

impl Workspace {
    /// Reopens the tabs of the last run, or one tab at the start folder when a
    /// folder is given on the command line or nothing was saved.
    pub(super) fn restore(&mut self, initial: Option<Vec<TabSpec>>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(specs) = initial {
            // A secondary window: tabs as asked, shared bits (pins, sizes)
            // from the saved session, but the UI scale stays as it is now.
            let mode = scale_mode(cx);
            if let Some(saved) = session::load() {
                self.restore_rest(&saved, window, cx);
            }
            set_scale_mode(mode, cx);
            self.ui_scale = mode.effective();
            self.sync_auto_scale(window, cx);
            if specs.is_empty() {
                self.add_tab(PathBuf::from(fs::HOME), window, cx);
            }
            for spec in specs {
                self.open_spec(spec, window, cx);
            }
            return;
        }
        // Folders from the command line (primary instance) open on top.
        let (args, args_local) = if self.owner {
            split_targets(crate::instance::arg_paths())
        } else {
            (Vec::new(), Vec::new())
        };
        let saved = session::load()
            .filter(|_| self.owner && !crate::no_session())
            .filter(|s| !s.tabs.is_empty());
        let Some(saved) = saved else {
            let has_ready = !args.is_empty();
            if !has_ready {
                // Keep at least one tab open before the first frame; if local
                // CLI paths resolve below, the first one replaces this tab.
                self.add_tab(start_path(), window, cx);
            }
            for spec in args {
                self.open_spec(spec, window, cx);
            }
            self.open_local_targets(args_local, !has_ready, window, cx);
            return;
        };
        self.restore_saved(saved, window, cx);
        for spec in args {
            self.open_spec(spec, window, cx);
        }
        self.open_local_targets(args_local, false, window, cx);
    }

    /// Resolves local command-line paths off the UI thread, then opens them.
    fn open_local_targets(
        &mut self,
        paths: Vec<PathBuf>,
        replace_initial: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let specs = cx
                .background_spawn(async move { paths.iter().filter_map(|p| resolve_local_target(p)).collect::<Vec<_>>() })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let mut iter = specs.into_iter();
                if replace_initial && this.tabs.len() == 1
                    && let Some(first) = iter.next()
                {
                    this.navigate(first.left, window, cx);
                    if let Some(name) = first.select {
                        this.pane().update(cx, |p, _| p.select_name(name));
                    }
                }
                for spec in iter {
                    this.open_spec(spec, window, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn restore_saved(&mut self, saved: Session, window: &mut Window, cx: &mut Context<Self>) {
        self.preview_bottom = saved.preview_bottom;
        self.wide_preview_off = saved.wide_preview_off;
        self.preview_h = saved.preview_h.unwrap_or(PREVIEW_H).clamp(120., 1200.);
        self.sidebar_tree = saved.sidebar_tree;
        self.rail_collapsed = saved.rail_collapsed;
        if saved.per_pane && saved.side_tabs.iter().all(|s| !s.is_empty()) {
            for side in 0..2 {
                for p in &saved.side_tabs[side] {
                    let pane = self.new_pane(restore_session_path(p.clone()), window, cx);
                    self.side_tabs[side].push(pane);
                }
                self.side_active[side] = saved.side_active[side].min(self.side_tabs[side].len() - 1);
            }
            self.per_pane = true;
            self.restore_rest(&saved, window, cx);
            self.show_sides(saved.tabs.get(saved.active).is_some_and(|t| t.right_active));
            self.activate(0, window, cx);
            return;
        }
        let ratio = saved.split.unwrap_or(0.5);
        for tab in saved.tabs.clone() {
            let (zoom, sort_col, sort_desc) = (tab.zoom_level(), tab.sort_col, tab.sort_desc);
            let view = match tab.view.as_deref() {
                Some("list") => Some(crate::pane::ViewMode::List),
                Some("columns") => Some(crate::pane::ViewMode::Columns),
                Some(v) if v.starts_with("timeline") => Some(crate::pane::ViewMode::Timeline),
                _ => None,
            };
            let layout = self.open_layout(&tab.layout_or_pair(ratio), restore_session_path, window, cx);
            let apply_view = |pane: &Entity<FilePane>, window: &mut Window, cx: &mut Context<Self>| {
                if zoom.is_some() || sort_col.is_some() || view.is_some() || tab.search_query.is_some() {
                    pane.update(cx, |p, cx| {
                        p.restore_session_view(
                            zoom,
                            view,
                            tab.view.as_deref(),
                            sort_col.map(|col| (col, sort_desc.unwrap_or(false))),
                            cx,
                        );
                        if let Some(q) = tab.search_query.clone()
                            && !q.trim().is_empty()
                        {
                            p.filter_open = true;
                            let val = q.clone();
                            p.filter.update(cx, |s, cx| s.set_value(val, window, cx));
                            p.set_filter(q, cx);
                        }
                    });
                }
            };
            for pane in layout.all_panes() {
                apply_view(pane, window, cx);
            }
            self.tabs.push(TabPanes {
                layout,
                pinned: tab.pinned,
                custom_title: tab.custom_title.filter(|s| !s.trim().is_empty()),
            });
            self.activate(self.tabs.len() - 1, window, cx);
        }
        self.restore_rest(&saved, window, cx);
        self.activate(saved.active, window, cx);
    }

    /// Everything of a saved session except the tabs.
    fn restore_rest(&mut self, saved: &Session, window: &mut Window, cx: &mut Context<Self>) {
        if saved.preview {
            self.preview = Some(cx.new(Preview::new));
        }
        self.pins = saved.pins.clone();
        // Drop legacy virtual pages (e.g. `downloads:///`) saved by older versions.
        self.recent = saved
            .recent
            .iter()
            .filter(|p| crate::location::Location::parse(p).caps().has(crate::location::LocationCaps::CAN_RECENT))
            .cloned()
            .collect();
        let mode = ScaleMode {
            manual: session::manual_scale(saved.ui_scale, saved.ui_scale_auto),
            auto: crate::ui::auto_scale_of(window, cx),
        };
        set_scale_mode(mode, cx);
        crate::ui::set_dpi(window.scale_factor());
        self.ui_scale = mode.effective();
        self.recent_net = saved.recent_net.clone();
        self.sidebar_w = saved.sidebar_w.unwrap_or(SIDEBAR_W).clamp(SIDEBAR_MIN_W, 600.);
        self.preview_w = saved.preview_w.unwrap_or(PREVIEW_W).clamp(180., 1200.);
        self.split = saved.split.unwrap_or(0.5).clamp(0.15, 0.85);
    }

    // ---- Named workspaces ---------------------------------------------------

    /// Snapshots the current window's tabs, panes, split and preview visibility.
    pub(super) fn capture_named_workspace(&self, name: &str, cx: &App) -> NamedWorkspace {
        let state = self.session(cx);
        NamedWorkspace {
            name: name.trim().to_string(),
            tabs: state.tabs,
            active: state.active,
            per_pane: state.per_pane,
            side_tabs: state.side_tabs,
            side_active: state.side_active,
            split: Some(self.split),
            preview: self.preview.is_some(),
            color: None,
        }
    }

    fn capture_pane_view(pane: &Entity<FilePane>, cx: &App) -> crate::session::PaneViewSpec {
        let p = pane.read(cx);
        let (sort_col, sort_desc) = p.sort_state();
        crate::session::PaneViewSpec {
            zoom_f: p.zoom(),
            view: match p.view_mode() {
                crate::pane::ViewMode::List => Some("list".into()),
                crate::pane::ViewMode::Columns => Some("columns".into()),
                crate::pane::ViewMode::Timeline => Some(p.timeline_state()),
                _ => None,
            },
            sort_col,
            sort_desc,
        }
    }

    fn apply_pane_view(pane: &Entity<FilePane>, spec: &crate::session::PaneViewSpec, cx: &mut Context<Self>) {
        let view = match spec.view.as_deref() {
            Some("list") => Some(crate::pane::ViewMode::List),
            Some("columns") => Some(crate::pane::ViewMode::Columns),
            Some(v) if v.starts_with("timeline") => Some(crate::pane::ViewMode::Timeline),
            _ => None,
        };
        let timeline = spec.view.clone().unwrap_or_default();
        pane.update(cx, |p, cx| {
            p.set_zoom(spec.zoom_f, cx);
            if view == Some(crate::pane::ViewMode::Timeline) {
                p.restore_timeline(&timeline, cx);
            } else if let Some(v) = view {
                p.set_view_mode(v, cx);
            }
            p.set_sort_state(spec.sort_col, spec.sort_desc, cx);
        });
    }

    fn capture_workspace_snapshot(&self, label: String, cx: &App) -> crate::session::WorkspaceSnapshot {
        let tab_pane_views = self
            .tabs
            .iter()
            .map(|t| t.layout.all_panes().into_iter().map(|p| Self::capture_pane_view(p, cx)).collect())
            .collect();
        let side_pane_views = [0, 1].map(|s| {
            self.side_tabs[s]
                .iter()
                .map(|p| Self::capture_pane_view(p, cx))
                .collect()
        });
        crate::session::WorkspaceSnapshot {
            workspace: self.capture_named_workspace(&label, cx),
            label,
            tab_pane_views,
            side_pane_views,
        }
    }

    /// Restores the workspace shown before the last named-workspace switch and
    /// swaps the current workspace into the snapshot so the user can toggle back.
    pub(crate) fn restore_previous_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(snap) = self.previous_workspace_snapshot.take() else { return false };
        let current_label = self
            .current_workspace_name
            .clone()
            .unwrap_or_else(|| tr("Текущие вкладки").to_string());
        let current = self.capture_workspace_snapshot(current_label, cx);
        self.previous_workspace_snapshot = Some(current);
        self.current_workspace_name = Some(snap.label.clone());
        self.apply_named_workspace_layout(
            &snap.workspace,
            Some((&snap.tab_pane_views, &snap.side_pane_views)),
            window,
            cx,
        );
        window.push_notification(tr("Предыдущие вкладки восстановлены"), cx);
        true
    }

    fn apply_saved_tab_view(pane: &Entity<FilePane>, tab: &SessionTab, window: &mut Window, cx: &mut Context<Self>) {
        let (zoom, sort_col, sort_desc) = (tab.zoom_level(), tab.sort_col, tab.sort_desc);
        let view = match tab.view.as_deref() {
            Some("list") => Some(crate::pane::ViewMode::List),
            Some("columns") => Some(crate::pane::ViewMode::Columns),
            Some(v) if v.starts_with("timeline") => Some(crate::pane::ViewMode::Timeline),
            _ => None,
        };
        if zoom.is_none() && sort_col.is_none() && view.is_none() && tab.search_query.is_none() {
            return;
        }
        let timeline = tab.view.clone().unwrap_or_default();
        let saved_search = tab.search_query.clone();
        pane.update(cx, |p, cx| {
            if let Some(z) = zoom {
                p.set_zoom(z, cx);
            }
            if view == Some(crate::pane::ViewMode::Timeline) {
                p.restore_timeline(&timeline, cx);
            } else if let Some(v) = view {
                p.set_view_mode(v, cx);
            }
            if let Some(col) = sort_col {
                p.set_sort_state(col, sort_desc.unwrap_or(false), cx);
            }
            if let Some(q) = saved_search
                && !q.trim().is_empty()
            {
                p.filter_open = true;
                let val = q.clone();
                p.filter.update(cx, |s, cx| s.set_value(val, window, cx));
                p.set_filter(q, cx);
            }
        });
    }

    /// Replaces the current tabs/panes with a named workspace snapshot.
    pub(super) fn apply_named_workspace(&mut self, saved: &NamedWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        let previous_label = self
            .current_workspace_name
            .clone()
            .unwrap_or_else(|| tr("Текущие вкладки").to_string());
        self.previous_workspace_snapshot = Some(self.capture_workspace_snapshot(previous_label, cx));
        self.current_workspace_name = Some(saved.name.clone());
        self.apply_named_workspace_layout(saved, None, window, cx);
        window.push_notification(
            trf(
                "Открыто рабочее пространство «{}». Предыдущие вкладки можно вернуть в меню «Рабочие пространства».",
                &[&saved.name],
            ),
            cx,
        );
    }

    fn apply_named_workspace_layout(
        &mut self,
        saved: &NamedWorkspace,
        pane_views: Option<(&[Vec<crate::session::PaneViewSpec>], &[Vec<crate::session::PaneViewSpec>; 2])>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = |p: PathBuf| {
            let loc = crate::location::Location::parse(&p);
            if loc.caps().has(crate::location::LocationCaps::RESTORE_AS_IS)
                || fs::is_network(&p)
                || p.is_dir()
                || fs::archive::split(&p).is_some()
            {
                p
            } else {
                start_path()
            }
        };
        self.close_overlays(cx);
        self.tab_menu = None;
        self.history_menu = None;
        self.drive_menu = None;
        self.crumb_menu = None;
        self.spring_tab = None;
        self.spring_crumb = None;
        self.spring_side = None;
        self.spring_tree = None;
        self.hop = None;
        self.wide_preview_open = false;
        // Preview visibility from the snapshot; reuse an open preview view.
        self.preview = if saved.preview {
            match self.preview.take() {
                Some(prev) => Some(prev),
                None => Some(cx.new(Preview::new)),
            }
        } else {
            if let Some(prev) = self.preview.take() {
                prev.update(cx, |p, _| p.dispose(window));
            }
            None
        };
        self.split = saved.split.unwrap_or(0.5).clamp(0.15, 0.85);
        self.tabs.clear();
        self.side_tabs = [Vec::new(), Vec::new()];
        self.side_active = [0, 0];
        self.per_pane = false;
        self.active = 0;

        if saved.per_pane && saved.side_tabs.iter().all(|side| !side.is_empty()) {
            for side in 0..2 {
                for (i, path) in saved.side_tabs[side].iter().enumerate() {
                    let pane = self.new_pane(existing(path.clone()), window, cx);
                    if let Some((_, side_views)) = pane_views
                        && let Some(spec) = side_views[side].get(i)
                    {
                        Self::apply_pane_view(&pane, spec, cx);
                    }
                    self.side_tabs[side].push(pane);
                }
                self.side_active[side] = saved.side_active[side].min(self.side_tabs[side].len() - 1);
            }
            self.per_pane = true;
            if pane_views.is_none() && saved.tabs.len() == 1 {
                let tab = &saved.tabs[0];
                if let Some(pane) = self.side_tabs[0].get(self.side_active[0]) {
                    Self::apply_saved_tab_view(pane, tab, window, cx);
                }
                if let Some(pane) = self.side_tabs[1].get(self.side_active[1]) {
                    Self::apply_saved_tab_view(pane, tab, window, cx);
                }
            }
            self.show_sides(saved.tabs.get(saved.active).is_some_and(|t| t.right_active));
            self.forget_closed_panes();
            self.activate(0, window, cx);
            self.update_preview(cx);
            cx.notify();
            return;
        }

        for (ti, tab) in saved.tabs.iter().enumerate() {
            let layout = self.open_layout(&tab.layout_or_pair(self.split), existing, window, cx);
            if let Some((tab_views, _)) = pane_views
                && let Some(views) = tab_views.get(ti)
            {
                for (pane, spec) in layout.all_panes().into_iter().zip(views.iter()) {
                    Self::apply_pane_view(pane, spec, cx);
                }
            } else {
                for pane in layout.all_panes() {
                    Self::apply_saved_tab_view(pane, tab, window, cx);
                }
            }
            self.tabs.push(TabPanes {
                layout,
                pinned: tab.pinned,
                custom_title: tab.custom_title.clone().filter(|s| !s.trim().is_empty()),
            });
        }
        if self.tabs.is_empty() {
            let pane = self.new_pane(start_path(), window, cx);
            self.tabs.push(TabPanes::new(SplitLayout::single(pane)));
        }
        self.forget_closed_panes();
        let active = saved.active.min(self.tabs.len().saturating_sub(1));
        self.activate(active, window, cx);
        self.update_preview(cx);
        cx.notify();
    }

    fn open_workspaces_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = cx.weak_entity();
        let view = cx.new(|cx| WorkspacesModal::new(workspace, window, cx));
        let input = view.read(cx).input.clone();
        let first = Cell::new(true);
        window.open_resizable_centered(cx, ResizableSpec::design(560., 520., 420., 340.), move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            dialog
                .title(crate::ui::dialog_title(tr("Рабочие пространства")))
                .on_ok(|_, _, _| false)
                .child(view.clone())
                .footer(
                crate::ui::Commands::default().child(
                        Button::new("ws-close")
                            .small()
                            .label(tr("Закрыть"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
        });
    }

    pub(super) fn on_open_workspaces(&mut self, _: &OpenWorkspaces, window: &mut Window, cx: &mut Context<Self>) {
        self.hop = None;
        self.open_workspaces_dialog(window, cx);
    }

    pub(super) fn session(&self, cx: &App) -> Session {
        Session {
            active: self.active,
            tabs: self
                .tabs
                .iter()
                .map(|t| {
                    let p = t.active().read(cx);
                    let (sort_col, sort_desc) = p.sort_state();
                    SessionTab {
                        left: t.left.read(cx).path.clone(),
                        right: t.right.as_ref().map(|r| r.read(cx).path.clone()),
                        right_active: t.right.as_ref() == Some(t.active()),
                        layout: Some(t.saved_layout(cx)),
                        zoom: Some(crate::pane::zoom_to_old(p.zoom())),
                        zoom_f: Some(p.zoom()),
                        sort_col: Some(sort_col),
                        sort_desc: Some(sort_desc),
                        pinned: t.pinned,
                        custom_title: t.custom_title.clone(),
                        search_query: {
                            let q = p.filter.read(cx).value();
                            (!q.trim().is_empty()).then(|| q.to_string())
                        },
                        search_mode: None,
                        view: match p.view_mode() {
                            crate::pane::ViewMode::List => Some("list".into()),
                            crate::pane::ViewMode::Columns => Some("columns".into()),
                            crate::pane::ViewMode::Timeline => Some(p.timeline_state()),
                            _ => None,
                        },
                    }
                })
                .collect(),
            // One opened for the ultrawide window comes back by itself.
            preview: self.preview.is_some() && !self.wide_preview_open,
            wide_preview_off: self.wide_preview_off,
            sidebar_w: Some(self.sidebar_w),
            preview_w: Some(self.preview_w),
            split: Some(self.split),
            pins: self.pins.clone(),
            recent_net: self.recent_net.clone(),
            ui_scale: scale_mode(cx).manual,
            ui_scale_auto: Some(scale_mode(cx).manual.is_none()),
            recent: self.recent.iter().take(200).cloned().collect(),
            preview_bottom: self.preview_bottom,
            preview_h: Some(self.preview_h),
            sidebar_tree: self.sidebar_tree,
            rail_collapsed: self.rail_collapsed,
            per_pane: self.per_pane,
            side_tabs: [0, 1].map(|s| self.side_tabs[s].iter().map(|p| p.read(cx).path.clone()).collect()),
            side_active: self.side_active,
            window_bounds: self.last_bounds,
            maximized: self.last_maximized,
        }
    }

    /// Saves the session shortly after the last change.
    pub(super) fn schedule_save(&mut self, cx: &mut Context<Self>) {
        if !self.owner {
            return;
        }
        self._save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
            let Ok(state) = this.update(cx, |this, cx| this.session(cx)) else { return };
            let generation = session::next_save_generation();
            cx.background_spawn(async move {
                if let Err(e) = session::save_with_generation(&state, generation) {
                    eprintln!("saving session failed: {e}");
                }
            })
            .await;
        }));
    }

    /// Opens the panes of a saved layout; `path_of` may replace a folder.
    pub(super) fn open_layout(
        &mut self,
        saved: &SessionLayout,
        path_of: impl Fn(PathBuf) -> PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SplitLayout<Entity<FilePane>> {
        SplitLayout::from_saved(saved, |p| {
            let pane = self.new_pane(path_of(p.path.clone()), window, cx);
            pane.update(cx, |pane, _| pane.restore_history(&p.back, &p.forward));
            pane
        })
    }

    /// Drops the subscriptions of panes no tab holds any more.
    pub(super) fn forget_closed_panes(&mut self) {
        let live: HashSet<EntityId> = self.all_panes().into_iter().map(|p| p.entity_id()).collect();
        self.pane_subs.retain(|id, _| live.contains(id));
        self.reconcile_transfer_pin();
    }
}
