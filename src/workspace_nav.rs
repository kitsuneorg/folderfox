//! History and breadcrumb menus, navigation, tool pages, layout, focus and spring-loading.

use super::*;

/// Tracks tab indices in most-recently-used order (front = most recent).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TabMru {
    order: Vec<usize>,
}

impl TabMru {
    /// Marks `ix` as the most recently used tab and drops out-of-range indices.
    pub(super) fn record(&mut self, ix: usize, len: usize) {
        self.order.retain(|&i| i < len && i != ix);
        if ix < len {
            self.order.insert(0, ix);
        }
    }

    /// Removes a closed tab index and shifts higher indices down by one.
    pub(super) fn remove(&mut self, removed: usize) {
        self.order.retain(|&i| i != removed);
        for i in &mut self.order {
            if *i > removed {
                *i -= 1;
            }
        }
    }

    /// Returns the most recently used tab other than `current`, if still in range.
    pub(super) fn previous(&self, current: usize, len: usize) -> Option<usize> {
        self.order.iter().copied().find(|&i| i != current && i < len)
    }

    /// Target tab for MRU switching; falls back to the previous tab index when
    /// no prior history exists yet.
    pub(super) fn switch_target(&self, current: usize, len: usize) -> Option<usize> {
        if len <= 1 {
            return None;
        }
        self.previous(current, len)
            .or_else(|| Some((current + len - 1) % len))
    }
}

/// UI-thread global storing per-window, per-side MRU tab histories without
/// modifying `Workspace`'s struct layout.
#[derive(Default)]
struct WorkspaceTabMru(std::collections::HashMap<(EntityId, usize), TabMru>);

impl Global for WorkspaceTabMru {}

/// The Back / Forward history popup and where it is anchored.
pub(super) struct HistoryMenu {
    pub(super) menu: Entity<PopupMenu>,
    pub(super) pos: Point<Pixels>,
    pub(super) _sub: Subscription,
}

/// The breadcrumb sibling/ancestor folder picker and where it is anchored.
pub(super) struct CrumbMenu {
    ws: WeakEntity<Workspace>,
    input: Entity<InputState>,
    items: Vec<PathBuf>,
    loading: bool,
    error: Option<String>,
    selected: usize,
    scroll: ScrollHandle,
    _sub: Subscription,
}

impl CrumbMenu {
    fn new(ws: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Фильтр")));
        let _sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.selected = 0;
                this.scroll.scroll_to_item(0);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.pick_selected(window, cx),
            _ => {}
        });
        Self {
            ws,
            input,
            items: Vec::new(),
            loading: true,
            error: None,
            selected: 0,
            scroll: ScrollHandle::new(),
            _sub,
        }
    }

    fn filtered(&self, cx: &App) -> Vec<PathBuf> {
        let q = self.input.read(cx).value().trim().to_lowercase();
        if q.is_empty() {
            return self.items.clone();
        }
        self.items
            .iter()
            .filter(|p| {
                p.to_string_lossy().to_lowercase().contains(&q)
                    || fs::display_name(p).to_lowercase().contains(&q)
            })
            .cloned()
            .collect()
    }

    fn pick(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.filtered(cx);
        let Some(path) = items.get(ix).cloned() else { return };
        self.accept(path, window, cx);
    }

    fn pick_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.filtered(cx);
        if items.is_empty() {
            return;
        }
        let ix = self.selected.min(items.len() - 1);
        self.accept(items[ix].clone(), window, cx);
    }

    fn accept(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let ws = self.ws.clone();
        let _ = ws.update(cx, |ws, cx| {
            ws.crumb_menu = None;
            ws.navigate(path, window, cx);
            cx.notify();
        });
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws = self.ws.clone();
        let _ = ws.update(cx, |ws, cx| {
            ws.crumb_menu = None;
            ws.focus_active(window, cx);
            cx.notify();
        });
    }
}

impl Render for CrumbMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = self.filtered(cx);
        let count = items.len();
        self.selected = self.selected.min(count.saturating_sub(1));
        let theme = cx.theme();
        let (fg, muted, hover, active, primary, border, danger) = (
            theme.foreground,
            theme.muted_foreground,
            theme.list_hover,
            theme.list_active,
            theme.primary,
            theme.border,
            theme.danger,
        );
        let mut rows = v_flex()
            .id("crumb-menu-list")
            .gap_0p5()
            .max_h(crate::ui::s(280.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        if self.loading {
            rows = rows.child(div().px_2().py_2().text_xs().text_color(muted).child(tr("Загрузка…")));
        } else if let Some(err) = &self.error {
            rows = rows.child(div().px_2().py_2().text_xs().text_color(danger).child(err.clone()));
        } else if items.is_empty() {
            rows = rows.child(div().px_2().py_2().text_xs().text_color(muted).child(tr("Ничего не найдено")));
        } else {
            for (i, path) in items.into_iter().enumerate() {
                let name = fs::display_name(&path);
                let full = path.to_string_lossy().into_owned();
                let selected = i == self.selected;
                rows = rows.child(
                    h_flex()
                        .id(("crumb-menu-item", i))
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .when(selected, |d| d.bg(active))
                        .when(!selected, |d| d.hover(move |s| s.bg(hover)))
                        .child(Icon::new(Lucide::Folder).size_3p5().flex_shrink_0().text_color(primary))
                        .child(
                            v_flex()
                                .min_w_0()
                                .child(div().text_sm().text_color(fg).truncate().child(name))
                                .child(div().text_xs().text_color(muted).truncate().child(full)),
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| this.pick(i, window, cx))),
                );
            }
        }
        v_flex()
            .id("crumb-menu")
            .key_context("CrumbMenu")
            .w(crate::ui::s(320.))
            .p_1()
            .gap_1()
            .rounded_md()
            .bg(theme.popover)
            .border_1()
            .border_color(border)
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| match ev
                .keystroke
                .key
                .as_str()
            {
                "escape" => {
                    cx.stop_propagation();
                    this.close(window, cx);
                }
                "down" => {
                    cx.stop_propagation();
                    let items = this.filtered(cx);
                    if !items.is_empty() {
                        this.selected = (this.selected + 1).min(items.len() - 1);
                        this.scroll.scroll_to_item(this.selected);
                        cx.notify();
                    }
                }
                "up" => {
                    cx.stop_propagation();
                    let items = this.filtered(cx);
                    if !items.is_empty() {
                        this.selected = this.selected.saturating_sub(1);
                        this.scroll.scroll_to_item(this.selected);
                        cx.notify();
                    }
                }
                "enter" => {
                    cx.stop_propagation();
                    this.pick_selected(window, cx);
                }
                _ => {}
            }))
            .child(Input::new(&self.input).small())
            .child(rows)
    }
}

impl Workspace {
    pub(super) fn push_closed_tab(&mut self, spec: TabSpec) {
        self.closed_tabs.push(spec);
        if self.closed_tabs.len() > RECENT_CLOSED_MAX {
            let extra = self.closed_tabs.len() - RECENT_CLOSED_MAX;
            self.closed_tabs.drain(..extra);
        }
    }

    pub(super) fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 || ix >= self.tabs.len() || self.tabs[ix].pinned {
            return;
        }
        let removed = self.tabs.remove(ix);
        self.remove_tab_mru(0, ix, cx);
        self.push_closed_tab(TabSpec::of_tab(&removed, cx));
        self.forget_closed_panes();
        let next = if self.active > ix || self.active == self.tabs.len() {
            self.active.saturating_sub(1)
        } else {
            self.active
        };
        self.activate(next, window, cx);
    }

    #[allow(dead_code)]
    pub(super) fn record_tab_mru(&self, side: usize, ix: usize, len: usize, cx: &mut Context<Self>) {
        let key = (cx.entity_id(), side);
        cx.default_global::<WorkspaceTabMru>()
            .0
            .entry(key)
            .or_default()
            .record(ix, len);
    }

    pub(super) fn remove_tab_mru(&self, side: usize, removed: usize, cx: &mut Context<Self>) {
        let key = (cx.entity_id(), side);
        if let Some(mru) = cx.default_global::<WorkspaceTabMru>().0.get_mut(&key) {
            mru.remove(removed);
        }
    }

    /// Switches to the most recently used previous tab (without affecting
    /// sequential `NextTab`/`PrevTab` navigation).
    #[allow(dead_code)]
    pub(crate) fn switch_mru_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        let (side, current, len) = if self.per_pane {
            let side = self.active_side();
            (side, self.side_active[side], self.side_tabs[side].len())
        } else {
            (0, self.active, self.tabs.len())
        };
        let key = (cx.entity_id(), side);
        let target = {
            let mru = cx.default_global::<WorkspaceTabMru>().0.entry(key).or_default();
            mru.record(current, len);
            mru.switch_target(current, len)
        };
        let Some(target) = target else { return };
        self.record_tab_mru(side, target, len, cx);
        if self.per_pane {
            self.activate_side(side, target, window, cx);
        } else {
            self.activate(target, window, cx);
        }
    }

    pub(super) fn on_reopen_tab(&mut self, _: &ReopenTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(spec) = self.closed_tabs.pop() {
            self.close_overlays(cx);
            self.open_spec(spec, window, cx);
        }
    }

    pub(crate) fn navigate(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.crumb_menu = None;
        self.pane().update(cx, |pane, cx| pane.navigate(path, window, cx));
        self.sync_search_placeholder(window, cx);
    }

    /// Updates the search field hint on search-mode, navigation and pane
    /// changes; kept out of `render()` so painting never mutates the input.
    pub(super) fn sync_search_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.pane().read(cx).path.clone();
        let engine = crate::settings::General::get(cx).search_engine();
        if (here.clone(), engine, self.search_mode) == self.search_scope {
            return;
        }
        use crate::everything::Engine;
        let scope_hint = match engine {
            Engine::Builtin | Engine::Fzf if !crate::location::Location::parse(&here).is_home() => {
                trf("Поиск в «{}»", &[&fs::display_name(&here)])
            }
            Engine::Index | Engine::FolderFox => tr("Поиск по индексу").to_string(),
            _ => tr("Поиск").to_string(),
        };
        let hint = crate::workspace_tools::placeholder_for_mode(self.search_mode, &scope_hint);
        self.search.update(cx, |s, cx| s.set_placeholder(hint, window, cx));
        self.search_scope = (here, engine, self.search_mode);
    }

    pub(super) fn open_sibling_menu(
        &mut self,
        dir: PathBuf,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_crumb_menu(Some(dir), None, pos, window, cx);
    }

    pub(super) fn open_ancestor_menu(
        &mut self,
        paths: Vec<PathBuf>,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_crumb_menu(None, Some(paths), pos, window, cx);
    }

    fn open_crumb_menu(
        &mut self,
        dir: Option<PathBuf>,
        items: Option<Vec<PathBuf>>,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab_menu = None;
        self.history_menu = None;
        self.drive_menu = None;
        let ws = cx.entity().downgrade();
        let view = cx.new(|cx| CrumbMenu::new(ws, window, cx));
        let input = view.read(cx).input.clone();
        self.crumb_menu = Some((view.clone(), pos));
        if let Some(items) = items {
            view.update(cx, |menu, cx| {
                menu.items = items;
                menu.loading = false;
                cx.notify();
            });
            let focus_input = input.clone();
            window.defer(cx, move |window, cx| {
                focus_input.update(cx, |input, cx| input.focus(window, cx));
            });
        } else if let Some(dir) = dir {
            let focus_input = input.clone();
            window.defer(cx, move |window, cx| {
                focus_input.update(cx, |input, cx| input.focus(window, cx));
            });
            let menu = view.clone();
            cx.spawn_in(window, async move |this, cx| {
                let result = cx.background_spawn(async move { list_subdirectories(&dir) }).await;
                let _ = this.update_in(cx, |ws, window, cx| {
                    if ws.crumb_menu.as_ref().is_some_and(|(v, _)| v == &menu) {
                        let (items, error) = match result {
                            Ok(items) => (items, None),
                            Err(err) => (Vec::new(), Some(err)),
                        };
                        menu.update(cx, |menu, cx| {
                            menu.items = items;
                            menu.error = error;
                            menu.loading = false;
                            cx.notify();
                        });
                        input.update(cx, |input, cx| input.focus(window, cx));
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn on_new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        let pane = self.pane().read(cx);
        // One list of the downloads is enough.
        let path = if matches!(pane.location(), crate::location::Location::Downloads) {
            start_path()
        } else {
            pane.path.clone()
        };
        self.add_tab(path, window, cx);
        self.open_wide_dual(window, cx);
    }

    pub(super) fn on_open_disk_usage(&mut self, _: &OpenDiskUsage, window: &mut Window, cx: &mut Context<Self>) {
        let (dir, can_walk) = {
            let pane = self.pane().read(cx);
            (pane.path.clone(), pane.caps().has(crate::location::LocationCaps::WALK))
        };
        if !can_walk {
            self.add_tab(PathBuf::from(crate::disk_usage::URI), window, cx);
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let page = cx
                .background_executor()
                .spawn(async move {
                    if fs::archive::split(&dir).is_none() && dir.is_dir() {
                        crate::disk_usage::page_of_root(&dir)
                    } else {
                        PathBuf::from(crate::disk_usage::URI)
                    }
                })
                .await;
            let _ = this.update_in(cx, |ws, window, cx| ws.add_tab(page, window, cx));
        })
        .detach();
    }

    /// The tab with the downloads; the one that is open already, if any.
    pub(crate) fn on_open_downloads(&mut self, _: &OpenDownloads, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::settings::General::get(cx).ui.downloads_tab {
            return;
        }
        let open = |t: &TabPanes| matches!(t.active().read(cx).location(), crate::location::Location::Downloads);
        match self.tabs.iter().position(open) {
            Some(ix) => self.activate(ix, window, cx),
            None => self.add_tab(PathBuf::from(crate::downloads_ui::URI), window, cx),
        }
    }

    pub(super) fn on_open_shelf(&mut self, _: &OpenShelf, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.pane().read(cx).path.clone();
        crate::shelf::open(dir, window, cx);
    }

    pub(super) fn on_open_organizer(&mut self, _: &OpenOrganizer, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.pane().read(cx).path.clone();
        let ws = cx.entity().downgrade();
        let on_close: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |window, cx| {
            let _ = ws.update(cx, |this, cx| this.close_tool(window, cx));
        });
        let view = crate::organizer::open_view(dir.clone(), Some(on_close), window, cx);
        self.open_tool(crate::workspace_tools::EmbeddedTool::Organizer { dir, view }, window, cx);
    }

    pub(super) fn on_open_git(&mut self, _: &OpenGitPanel, window: &mut Window, cx: &mut Context<Self>) {
        let cur = self.pane().read(cx).path.clone();
        let dir = crate::git_ui::target(&cur).unwrap_or(cur);
        let page = crate::git_ui::page(&dir);
        let open = |t: &TabPanes| t.active().read(cx).path == page;
        match self.tabs.iter().position(open) {
            Some(ix) => {
                self.activate(ix, window, cx);
                if let Some(git) = self.pane().read(cx).git_view().cloned() {
                    git.update(cx, |g, cx| g.refresh(cx));
                }
            }
            None => self.add_tab(page, window, cx),
        }
    }

    pub(super) fn on_open_clouds(&mut self, _: &OpenCloudManager, window: &mut Window, cx: &mut Context<Self>) {
        self.open_cloud_dialog(window, cx);
    }

    /// The add/remove dialog for cloud accounts; an account clicked there opens in the pane.
    pub(super) fn open_cloud_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        crate::cloud_ui::open(
            Rc::new(move |path, window, cx| pane.update(cx, |p, cx| p.navigate(path, window, cx))),
            window,
            cx,
        );
    }

    pub(super) fn on_open_localsend(&mut self, _: &OpenLocalSend, window: &mut Window, cx: &mut Context<Self>) {
        let sel = self.pane().read(cx).selected_paths();
        crate::localsend_ui::open(sel, window, cx);
    }

    pub(super) fn on_close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        if self.per_pane {
            let side = self.active_side();
            #[cfg(target_os = "macos")]
            if self.side_tabs[side].len() <= 1 && self.side_tabs[1 - side].len() <= 1 {
                window.remove_window();
                return;
            }
            self.close_side_tab(side, self.side_active[side], window, cx);
            return;
        }
        #[cfg(target_os = "macos")]
        if self.tabs.len() <= 1 && !self.tabs.first().is_some_and(|t| t.pinned) {
            window.remove_window();
            return;
        }
        self.close_tab(self.active, window, cx);
    }

    pub(super) fn on_next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        if self.per_pane {
            let side = self.active_side();
            let n = self.side_tabs[side].len();
            self.activate_side(side, (self.side_active[side] + 1) % n, window, cx);
            return;
        }
        self.activate((self.active + 1) % self.tabs.len(), window, cx);
    }

    pub(super) fn on_prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(cx);
        if self.per_pane {
            let side = self.active_side();
            let n = self.side_tabs[side].len();
            self.activate_side(side, (self.side_active[side] + n - 1) % n, window, cx);
            return;
        }
        let n = self.tabs.len();
        self.activate((self.active + n - 1) % n, window, cx);
    }

    /// Starts loading the small folder summary used by tab and breadcrumb
    /// hover cards, unless it is cached or already in flight.
    pub(super) fn prefetch_folder_summary(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.hover_summaries.contains_key(&path) {
            return;
        }
        if self.hover_summaries.len() >= 512 {
            self.hover_summaries.clear();
        }
        self.hover_summaries.insert(path.clone(), FolderSummaryState::Loading);
        cx.spawn(async move |this, cx| {
            let probe = path.clone();
            let summary = cx.background_spawn(async move { measure_folder_summary(&probe) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.hover_summaries.get(&path) == Some(&FolderSummaryState::Loading) {
                    let state = summary
                        .map(FolderSummaryState::Ready)
                        .unwrap_or(FolderSummaryState::Unavailable);
                    this.hover_summaries.insert(path, state);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn on_focus_next_region(&mut self, _: &FocusNextRegion, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_focus_region(true, window, cx);
    }

    pub(super) fn on_focus_prev_region(&mut self, _: &FocusPrevRegion, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_focus_region(false, window, cx);
    }

    /// Single source of truth for whether the Preview pane is hidden by the active page.
    pub(super) fn hides_preview(&self, cx: &App) -> bool {
        let loc = self.pane().read(cx).location();
        loc.is_page() && !loc.is_home()
    }

    /// Pure, zero-I/O command context snapshot shared by CommandBar, Palette, Menu, and tests.
    pub fn command_ctx(&self, cx: &App) -> crate::commands::CommandCtx {
        let tab = &self.tabs[self.active];
        let active_pane = tab.active().read(cx);
        let pane_has_local_file = |p: &FilePane| -> bool {
            !p.selected_local_files(1).is_empty()
                || p.cursor_item().is_some_and(|(path, e)| p.is_comparable_local_file(&path, e.is_dir))
        };
        let other = tab.inactive();
        let (other_loc, other_caps, other_has_local_file) = match other {
            Some(o) => {
                let p = o.read(cx);
                (Some(p.location().clone()), Some(p.caps()), pane_has_local_file(p))
            }
            None => (None, None, false),
        };
        let transfer_other_loc = self.transfer_target_pane().map(|o| o.read(cx).location().clone());
        crate::commands::CommandCtx {
            loc: active_pane.location().clone(),
            caps: active_pane.caps(),
            searching: active_pane.is_search(),
            selection_count: active_pane.selection_count(),
            selected_local_file_count: active_pane.selected_local_files(3).len(),
            has_local_file: pane_has_local_file(active_pane),
            has_other_pane: other.is_some(),
            other_loc,
            transfer_other_loc,
            other_caps,
            other_has_local_file,
            in_trash: active_pane.in_trash(),
            ui: crate::settings::General::get(cx).ui,
            downloads_offered: crate::downloads_ui::offered(cx),
            split_count: tab.layout.ids().len(),
        }
    }

    /// Resets workspace chrome visibility and pane proportions to safe defaults.
    pub(super) fn on_reset_ui_layout(&mut self, _: &ResetUiLayout, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_mode = false;
        self.rail_collapsed = false;
        self.preview_bottom = false;
        self.sidebar_w = SIDEBAR_W;
        self.preview_w = PREVIEW_W;
        self.preview_h = PREVIEW_H;
        self.split = 0.5;
        let mut g = crate::settings::General::get(cx);
        g.ui.show_sidebar = true;
        g.ui.show_status_bar = true;
        g.ui.command_bar = true;
        crate::settings::set_general(g, cx);
        self.schedule_save(cx);
        self.focus_active(window, cx);
        window.push_notification(tr("Расположение интерфейса восстановлено"), cx);
        cx.notify();
    }

    /// Cycles keyboard focus predictably across visible UI regions (`Ctrl+F6` / `Ctrl+Shift+F6`):
    /// Shared chrome visibility/collapse calculation used by both `render()` and
    /// `Ctrl+F6` (`cycle_focus_region`) so keyboard focus never targets a hidden
    /// sidebar or preview pane.
    pub(super) fn chrome_layout(&self, width: f32, ui: &crate::settings::UiConfig, cx: &App) -> ChromeLayout {
        let design = crate::design::resolve::ResolvedDesign::get(cx);
        let sw = splitter_thickness(&design);
        let width = (width - design.islands_gap * 2.0).max(0.);
        let focus = self.focus_mode;
        let lists = self.tabs[self.active].layout.columns() as f32;
        let need = lists * PANE_MIN_W + (lists - 1.) * sw;
        let vertical_tabs = ui.tab_style == "vertical" && !self.per_pane;
        let sidebar = ui.show_sidebar && !focus;
        let tabs_rail_alone = vertical_tabs && !sidebar && !focus;
        let preview_visible = self.preview.is_some() && !focus && !self.hides_preview(cx);
        let preview_right = preview_visible && !self.preview_bottom;
        let preview_w = if preview_right { self.preview_w + sw } else { 0. };
        let narrow = width < 720.
            || (sidebar && width - (self.sidebar_w + sw) - preview_w < need)
            || (tabs_rail_alone && width - 48. - preview_w < need);
        let effective_rail = self.rail_collapsed || narrow;
        let left_w = if tabs_rail_alone {
            48.
        } else if !sidebar {
            0.
        } else if effective_rail {
            48.
        } else {
            self.sidebar_w + sw
        };
        let preview_down = self.preview_bottom || (preview_right && width - left_w - preview_w < need);
        ChromeLayout {
            vertical_tabs,
            sidebar,
            tabs_rail_alone,
            preview_visible,
            effective_rail,
            preview_down,
        }
    }

    /// Sidebar -> every pane in tree order -> Preview (if open and visible) -> Address bar.
    pub(super) fn cycle_focus_region(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Region {
            Sidebar,
            Pane(PaneId),
            Preview,
            Address,
        }
        let ui = crate::settings::General::get(cx).ui;
        let width = f32::from(window.viewport_size().width) / crate::ui::scale();
        let chrome = self.chrome_layout(width, &ui, cx);
        let tab = &self.tabs[self.active];

        let mut regions = Vec::with_capacity(5);
        if chrome.sidebar && !chrome.effective_rail {
            regions.push(Region::Sidebar);
        }
        regions.extend(tab.layout.ids().into_iter().map(Region::Pane));
        if chrome.preview_visible {
            regions.push(Region::Preview);
        }
        regions.push(Region::Address);

        let cur_ix = regions.iter().position(|r| match r {
            Region::Sidebar => self.sidebar_focus.is_focused(window),
            Region::Pane(id) => tab.layout.get(*id).is_some_and(|p| p.read(cx).focus_handle().is_focused(window)),
            Region::Preview => self.preview.as_ref().is_some_and(|p| p.read(cx).focus_handle().is_focused(window)),
            Region::Address => self.address_editing && self.address.focus_handle(cx).is_focused(window),
        });
        let Some(next_ix) = cycle_region_index(cur_ix, regions.len(), forward) else {
            return;
        };
        let target = regions[next_ix];
        if target != Region::Address && self.address_editing {
            self.address_editing = false;
            self.clear_suggestions();
        }
        match target {
            Region::Sidebar => self.sidebar_focus.focus(window, cx),
            Region::Pane(id) => {
                self.tabs[self.active].layout.set_active(id);
                self.focus_active(window, cx);
                self.update_preview(cx);
                self.force_sync_address(window, cx);
            }
            Region::Preview => {
                if let Some(preview) = self.preview.clone() {
                    preview.read(cx).focus_handle().focus(window, cx);
                }
            }
            Region::Address => {
                self.on_focus_address(&FocusAddress, window, cx);
                return;
            }
        }
        cx.notify();
    }

    /// Dev builds only: regenerates the test sandbox and opens it.
    pub(super) fn on_create_test_data(&mut self, _: &CreateTestData, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(feature = "dev")]
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_spawn(async move { crate::devdata::generate(&crate::devdata::default_root()) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match res {
                Ok(dir) => {
                    this.navigate(dir, window, cx);
                    window.push_notification(tr("Тестовые данные созданы"), cx);
                }
                Err(e) => window.push_notification(trf("Тестовые данные: {}", &[&crate::i18n::say(&e)]), cx),
            });
        })
        .detach();
        #[cfg(not(feature = "dev"))]
        let _ = (window, cx);
    }

    pub(super) fn on_open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_view.is_some() {
            self.close_settings(window, cx);
            return;
        }
        if let Some(old) = self.tool_view.take() {
            old.cleanup(cx);
        }
        let ws = cx.entity().downgrade();
        let view = cx.new(|cx| SettingsView::new(ws, window, cx));
        self.settings_view = Some(view);
        cx.notify();
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_view.take().is_some() {
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    /// Closes any full-window overlay (`Settings` or embedded tool) and releases
    /// its resources so a newly opened tab/folder is always visible immediately.
    pub(crate) fn close_overlays(&mut self, cx: &mut App) {
        self.settings_view = None;
        self.crumb_menu = None;
        if let Some(old) = self.tool_view.take() {
            old.cleanup(cx);
        }
    }

    pub(crate) fn open_tool(
        &mut self,
        tool: crate::workspace_tools::EmbeddedTool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_overlays(cx);
        self.tool_view = Some(tool);
        // Move focus off the hidden file pane onto Workspace so Esc closes the
        // embedded tool immediately even when opened via keyboard/palette.
        window.focus(&self.root_focus, cx);
        cx.notify();
    }

    pub(crate) fn close_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = self.tool_view.take() {
            old.cleanup(cx);
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    pub(super) fn on_focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        // Shown while used even when hidden in the settings.
        self.search_open = true;
        cx.notify();
        self.search.update(cx, |input, cx| input.focus(window, cx));
    }

    pub(super) fn on_focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane().clone();
        let filter = pane.update(cx, |p, cx| {
            p.filter_open = true;
            cx.notify();
            p.filter.clone()
        });
        cx.notify();
        filter.update(cx, |input, cx| input.focus(window, cx));
    }

    pub(super) fn arm_spring_crumb(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.spring_crumb.as_ref() == Some(&path) {
            return;
        }
        self.spring_crumb = Some(path.clone());
        self.spring_tab = None;
        self.spring_side = None;
        self.spring_tree = None;
        self._spring_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if cx.has_active_drag() && this.spring_crumb.as_ref() == Some(&path) {
                    this.spring_crumb = None;
                    this._spring_task = None;
                    this.navigate(path, window, cx);
                } else if this.spring_crumb.as_ref() == Some(&path) {
                    this.spring_crumb = None;
                    this._spring_task = None;
                }
            });
        }));
    }

    pub(super) fn arm_spring_side(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.spring_side.as_ref() == Some(&path) {
            return;
        }
        self.spring_side = Some(path.clone());
        self.spring_tab = None;
        self.spring_crumb = None;
        self.spring_tree = None;
        self._spring_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if cx.has_active_drag() && this.spring_side.as_ref() == Some(&path) {
                    this.spring_side = None;
                    this._spring_task = None;
                    this.navigate(path, window, cx);
                } else if this.spring_side.as_ref() == Some(&path) {
                    this.spring_side = None;
                    this._spring_task = None;
                }
            });
        }));
    }

    pub(super) fn arm_spring_tree(&mut self, path: PathBuf, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.spring_tree.as_ref() == Some(&path) {
            return;
        }
        self.spring_tree = Some(path.clone());
        self.spring_tab = None;
        self.spring_crumb = None;
        self.spring_side = None;
        self._spring_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if cx.has_active_drag() && this.spring_tree.as_ref() == Some(&path) {
                    this.spring_tree = None;
                    this._spring_task = None;
                    if !open {
                        this.tree.toggle(&path, false);
                        cx.notify();
                    } else if this.pane().read(cx).path != path {
                        this.navigate(path, window, cx);
                    }
                } else if this.spring_tree.as_ref() == Some(&path) {
                    this.spring_tree = None;
                    this._spring_task = None;
                }
            });
        }));
    }

    pub(super) fn clear_spring(&mut self) {
        self.spring_tab = None;
        self.spring_crumb = None;
        self.spring_side = None;
        self.spring_tree = None;
        self._spring_task = None;
    }
}

#[cfg(test)]
mod tab_mru_tests {
    use super::TabMru;

    #[test]
    fn records_toggles_and_shifts_on_remove() {
        let mut mru = TabMru::default();
        assert_eq!(mru.switch_target(0, 1), None);
        assert_eq!(mru.switch_target(0, 3), Some(2));

        mru.record(0, 4);
        mru.record(2, 4);
        assert_eq!(mru.previous(2, 4), Some(0));
        assert_eq!(mru.switch_target(2, 4), Some(0));

        // Toggling back puts 0 at the front and keeps 2 as previous.
        mru.record(0, 4);
        assert_eq!(mru.previous(0, 4), Some(2));

        // Removing tab 1 shifts index 2 down to 1.
        mru.remove(1);
        assert_eq!(mru.previous(0, 3), Some(1));

        // Removing the active tab preserves the remaining previous tab.
        mru.remove(0);
        assert_eq!(mru.previous(0, 2), None);
        assert_eq!(mru.switch_target(0, 2), Some(1));
    }
}
