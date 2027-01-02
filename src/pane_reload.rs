//! Folder loading, view rebuilds and selection restore.

use super::*;

impl FilePane {
    #[cfg(test)]
    pub(crate) fn test_refresh_count(&self) -> usize {
        self.refresh_count
    }

    /// The refresh button: the disk analyzer recounts, Git reloads status, lists reload.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.refresh_count = self.refresh_count.wrapping_add(1);
        }
        match &self.page_view {
            PageView::Disk(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.rescan(cx));
            }
            PageView::Git(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.refresh(cx));
            }
            _ => self.reload(cx),
        }
    }

    pub fn downloads_view(&self) -> Option<&Entity<crate::downloads_ui::DownloadsView>> {
        match &self.page_view {
            PageView::Downloads(v) => Some(v),
            _ => None,
        }
    }

    pub fn git_view(&self) -> Option<&Entity<crate::git_ui::GitModal>> {
        match &self.page_view {
            PageView::Git(v) => Some(v),
            _ => None,
        }
    }

    pub(crate) fn ensure_git_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let crate::location::Location::Git(target) = &self.loc else {
            if matches!(self.page_view, PageView::Git(_)) {
                self.page_view = PageView::List;
            }
            return;
        };
        let dir = target.clone().unwrap_or_default();
        self.page_view = PageView::Git(cx.new(|cx| crate::git_ui::GitModal::new_page(dir, window, cx)));
    }

    pub fn disk_view(&self) -> Option<&Entity<crate::disk_usage::DiskView>> {
        match &self.page_view {
            PageView::Disk(v) => Some(v),
            _ => None,
        }
    }

    /// Drops an active inline rename (e.g. folder changed or item vanished) and
    /// returns focus to the pane if the inline input was holding focus.
    fn drop_inline_rename(&mut self, cx: &mut Context<Self>) {
        let Some(rename) = self.inline_rename.take() else { return };
        let fh = self.focus_handle.clone();
        let input_fh = rename.input.focus_handle(cx);
        let win = rename.window;
        cx.defer(move |cx| {
            let _ = win.update(cx, |_, window, cx| {
                if input_fh.is_focused(window) || window.focused(cx).is_none() {
                    window.focus(&fh, cx);
                }
            });
        });
    }

    /// Re-reads the current folder, keeping the selection and the view.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.hovered_tag = None;
        if self.inline_rename.as_ref().is_some_and(|r| !crate::util::path_eq(&r.dir, &self.path)) {
            self.drop_inline_rename(cx);
        }
        // A file operation or watcher rescan invalidates pre-read listings.
        read_ahead_invalidate_with_children(&self.path);
        // Finished moves/renames re-key their tags before the listing refreshes.
        crate::tags::apply_pending(cx);
        // A folder is still being read: read it once more afterwards, the
        // change may have come after its listing was taken. Starting over
        // instead would never show anything while changes keep coming.
        // (A search does not look at `dirty_watch`, so it is restarted.)
        if self.loading && (self.fresh || self.search.is_none()) {
            self.dirty_watch = true;
            return;
        }
        if self.pending_select.is_none() {
            self.pending_select = self.cursor_entry().map(|e| e.key());
        }
        self.last_row = self.cursor;
        match self.search.clone() {
            Some(query) => self.run_search(query, false, cx),
            None => self.load(self.path.clone(), false, cx),
        }
    }

    pub(super) fn load(&mut self, path: PathBuf, fresh: bool, cx: &mut Context<Self>) {
        self.clear_ghost_drop(cx);
        self.hovered_tag = None;
        let folder_changed = !crate::util::path_eq(&self.path, &path);
        if folder_changed {
            self.load_gen = self.load_gen.wrapping_add(1);
            self.drop_inline_rename(cx);
            self.freeze_order = false;
            self.changing_now.clear();
            self._changing_task = None;
            self.read_ahead_target = None;
            self._read_ahead_task = None;
            self.last_dropped_selection = None;
            self.restorable_cache.set(None);
            if self.pending_spring_restore.as_ref().is_some_and(|r| r.load_gen != self.load_gen) {
                self.pending_spring_restore = None;
            }
        }
        let parsed_loc = crate::location::Location::parse(&path);
        let cached = if fresh && !parsed_loc.is_page() {
            read_ahead_take(&path)
        } else {
            None
        };
        // Opening a folder ends a search.
        self.search_gen = self.search_gen.wrapping_add(1);
        self.cancel_content_search();
        self.search_snippets.clear();
        self.search = None;
        self.path = path.clone();
        self.loc = parsed_loc.clone();
        self.loc_caps_cache = None;
        self.listing.parent_row = self.wants_parent_row(cx);
        self.archive_drops_enabled = self.loc.is_on_disk();
        match &parsed_loc {
            crate::location::Location::Downloads => {
                self._disk_sub = None;
                if !matches!(self.page_view, PageView::Downloads(_)) {
                    let (pane, focus) = (cx.entity().downgrade(), self.focus_handle.clone());
                    self.page_view = PageView::Downloads(cx.new(|cx| {
                        crate::downloads_ui::DownloadsView::new(pane, focus, cx)
                    }));
                }
            }
            crate::location::Location::DiskUsage(_) => {
                if let PageView::Disk(view) = &self.page_view {
                    if fresh {
                        let view = view.clone();
                        view.update(cx, |v, cx| v.show(&path, cx));
                    }
                } else {
                    let (pane, focus) = (cx.entity().downgrade(), self.focus_handle.clone());
                    let dv = cx.new(|cx| crate::disk_usage::DiskView::new(pane, focus, &path, cx));
                    let sub = cx.observe(&dv, |_, _, cx| cx.emit(PaneEvent::Changed));
                    self.page_view = PageView::Disk(dv);
                    self._disk_sub = Some(sub);
                }
            }
            crate::location::Location::Git(_) => {
                self._disk_sub = None;
                if !matches!(self.page_view, PageView::Git(_)) {
                    self.page_view = PageView::List;
                }
            }
            _ => {
                self._disk_sub = None;
                self.page_view = PageView::List;
            }
        }
        self.fresh = fresh;
        self.reveal = fresh;
        self.loading = true;
        self.patch_gen = self.patch_gen.wrapping_add(1);
        self._patch_task = None;
        self.patch_busy = false;
        self.pending_watch_patch.clear();
        if fresh {
            // Counting the folders of the place just left is wasted work.
            self._sizes_job = None;
            self.sizes_busy = false;
            self.dirty_watch = false;
            self.pending_select = None;
            self.last_row = None;
            self.prop_cache.clear();
            self.prop_pending.clear();
            // Per-folder layout memory (cached in RAM, refreshed on mtime/size change).
            let layouts = cached_layouts();
            let feed = layouts.auto_group_downloads && crate::cloud_vfs::is_photo_feed(&path);
            let layout = layouts.get(&path).unwrap_or_else(|| folderfox_core::layouts::FolderLayout {
                group: feed.then(|| "date".into()),
                ..Default::default()
            });
            // A photo library opens with the newest first; the order used
            // before comes back in the next ordinary folder.
            if feed && self.sort_before_feed.is_none() {
                self.sort_before_feed = Some((self.listing.sort_col, self.listing.sort_desc));
                (self.listing.sort_col, self.listing.sort_desc) = (COL_MODIFIED, true);
                if self.listing.sort_secondary.is_some_and(|(c, _)| c == COL_MODIFIED) {
                    self.listing.sort_secondary = None;
                }
            } else if !feed && let Some((col, desc)) = self.sort_before_feed.take() {
                (self.listing.sort_col, self.listing.sort_desc) = (col, desc);
                if self.listing.sort_secondary.is_some_and(|(c, _)| c == col) {
                    self.listing.sort_secondary = None;
                }
            }
            self.listing.group = match layout.group.as_deref() {
                Some("date") => Group::Date,
                Some("kind") => Group::Kind,
                Some("size") => Group::Size,
                Some("letter") => Group::Letter,
                _ => Group::None,
            };
            self.listing.collapsed = self.collapsed_groups.get(&path).cloned().unwrap_or_default();
            // Drop the old folder's rows and any in-flight rebuild right away so
            // no stale search/folder rebuild can repopulate the new folder.
            self._rebuild_task = None;
            self.listing.clear();
            self.invalidate_lines();
            self.selected.clear();
            self.refresh_sel_stats();
            self.cursor = None;
            self.anchor = None;
            // Per-folder view and zoom saved by the user (or the session).
            let saved_view = layout.view.as_deref().and_then(parse_layout_view);
            let saved_zoom = layout.zoom.map(clamp_zoom);
            self.layout_view_saved = saved_view.is_some() || saved_zoom.is_some();
            self.restoring_layout = true;
            if self.layout_view_saved {
                if self.view_before_layout.is_none() {
                    let baseline = if self.auto_grid {
                        (ViewMode::Details, self.last_zoom[0])
                    } else {
                        (self.view_mode(), self.zoom)
                    };
                    self.view_before_layout = Some(baseline);
                }
                if let Some(mode) = saved_view {
                    self.set_view_mode(mode, cx);
                    if !matches!(mode, ViewMode::List | ViewMode::Columns | ViewMode::Timeline)
                        && let Some(z) = saved_zoom
                    {
                        self.set_zoom(z, cx);
                    }
                } else if let Some(z) = saved_zoom {
                    let mode = match level_at(z).kind {
                        ViewKind::Details => ViewMode::Details,
                        ViewKind::Tiles => ViewMode::Cards,
                        _ => ViewMode::Grid,
                    };
                    self.set_view_mode(mode, cx);
                    self.set_zoom(z, cx);
                }
            } else if let Some((mode, z)) = self.view_before_layout.take() {
                self.set_view_mode(mode, cx);
                if !matches!(mode, ViewMode::List | ViewMode::Columns | ViewMode::Timeline) {
                    self.set_zoom(z, cx);
                }
            }
            self.restoring_layout = false;
        }
        let had_cache = cached.is_some();
        if let Some(entries) = cached {
            self.loading = false;
            self.error = None;
            self.offline_banner = None;
            self.refresh_git(cx);
            self.listing.entries = entries;
            let select = self.pending_select.take();
            let last_row = self.last_row.take();
            // A big folder is sorted on a worker here too. If the quiet
            // refresh below comes first, its rebuild takes over this goal.
            self.after_rebuild(select, last_row, true, true, true, cx);
            self.compute_sizes(cx);
            self.shown += 1;
            self.adapt_timeline(cx);
            self.adapt_view(cx);
            cx.emit(PaneEvent::Listed);
            // The folder is open; the quiet refresh keeps cursor and selection.
            self.fresh = false;
            self.reveal = false;
        }
        let is_net = parsed_loc.caps().has(crate::location::LocationCaps::NETWORK)
            || (parsed_loc.is_on_disk() && fs::is_network(&path));
        self.sizes_local = !is_net;
        let bg_path = path.clone();
        let listing = cx.background_spawn(async move {
            let probed = crate::location::Location::probe(&bg_path);
            let mut span = crate::perf::span("listing");
            let listed = fs::list_dir(&bg_path);
            span.result(&listed);
            span.items(listed.as_ref().map_or(0, |e| e.len() as u64));
            drop(span);
            let res = match listed {
                Ok(entries) => {
                    if is_net {
                        crate::netcache::save_later(&bg_path, &entries);
                    }
                    Ok((entries, None))
                }
                Err(err) => {
                    if is_net && let Some(cached) = crate::netcache::load(&bg_path) {
                        let (entries, banner) = cached.into_listing();
                        Ok((entries, Some(banner)))
                    } else {
                        Err(err)
                    }
                }
            };
            (probed, res)
        });
        let load_path = path;
        self._load_task = Some(cx.spawn(async move |this, cx| {
            let (probed, result) = listing.await;
            let _ = this.update(cx, |this, cx| {
                if crate::util::path_eq(&this.path, &load_path) {
                    this.loc = probed;
                    this.archive_drops_enabled = this.loc.is_on_disk();
                }
                if had_cache {
                    // Cached rows are on screen: refresh quietly, keeping the
                    // cursor and selection.
                    this.apply_quiet_listing(&load_path, result, cx);
                } else {
                    this.apply_listing(result, cx);
                }
            });
        }));
        self.watch(cx);
        self.watch_trash(cx);
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    pub(super) fn apply_listing(
        &mut self,
        result: std::io::Result<(Vec<Entry>, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        self.loading = false;
        self.clear_hover_card(cx);
        self.hovered_row = None;
        if self.fresh {
            self.marks.clear();
            self.listing.dir_sizes.clear();
        }
        self.refresh_git(cx);
        let entries = match result {
            Ok((entries, None)) => {
                self.error = None;
                self.offline_banner = None;
                entries
            }
            Ok((entries, Some(banner))) => {
                self.error = None;
                self.offline_banner = Some(banner);
                entries
            }
            Err(e) => {
                // If the currently open local directory was deleted or moved away,
                // automatically step up to the nearest still-existing ancestor.
                if e.kind() == std::io::ErrorKind::NotFound
                    && !self.is_search()
                    && self.loc.is_on_disk()
                    && !fs::is_network(&self.path)
                    && !fs::archive::is_inside(&self.path)
                {
                    let gone = self.path.clone();
                    let gone_bg = gone.clone();
                    cx.spawn(async move |this, cx| {
                        let fallback = cx
                            .background_spawn(async move {
                                gone_bg.ancestors().skip(1).find(|p| p.is_dir()).map(Path::to_path_buf)
                            })
                            .await;
                        if let Some(parent) = fallback {
                            let _ = this.update(cx, |this, cx| {
                                if this.path == gone {
                                    this.path = parent.clone();
                                    this.load(parent, true, cx);
                                    cx.emit(PaneEvent::Changed);
                                }
                            });
                        }
                    })
                    .detach();
                }
                self.offline_banner = None;
                self.error = Some(trf("Не удалось открыть {}: {}", &[&self.path.display(), &crate::i18n::say(&e)]));
                Vec::new()
            }
        };
        if self.loc.is_trash() && self.error.is_none() {
            self.trash_sig = Some(crate::trash::signature_of_entries(&entries));
        }
        self.listing.entries = Arc::new(entries);
        let select = self.pending_select.take();
        let last_row = self.last_row.take();
        let (fresh, reveal) = (self.fresh, self.reveal);
        self.after_rebuild(select, last_row, fresh, reveal, fresh, cx);
        self.compute_sizes(cx);
        if fresh {
            self.shown += 1;
            self.adapt_timeline(cx);
            self.adapt_view(cx);
        }
        cx.emit(PaneEvent::Listed);
        if std::mem::take(&mut self.dirty_watch) {
            self.reload(cx);
        }
    }

    /// Applies a fresh read of a folder that was shown at once from the
    /// read-ahead cache: keep the cursor and selection instead of treating the
    /// listing as a newly opened folder.
    fn apply_quiet_listing(
        &mut self,
        path: &Path,
        result: std::io::Result<(Vec<Entry>, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        if !crate::util::path_eq(&self.path, path) || self.search.is_some() {
            return;
        }
        match result {
            Ok((entries, banner)) => {
                self.loading = false;
                self.error = None;
                self.offline_banner = banner;
                // Navigation can request selection after a cache hit has already rendered.
                let pending = self.pending_select.take().filter(|_| self.selected.is_empty() && !self.cursor_shown);
                let reveal = pending.is_some();
                let keep = pending.or_else(|| self.cursor_entry().map(|e| e.key()));
                let last_row = self.cursor;
                if self.loc.is_trash() && self.error.is_none() {
                    self.trash_sig = Some(crate::trash::signature_of_entries(&entries));
                }
                self.listing.entries = Arc::new(entries);
                self.after_rebuild(keep, last_row, false, reveal, reveal, cx);
                self.compute_sizes(cx);
                cx.emit(PaneEvent::Listed);
                if std::mem::take(&mut self.dirty_watch) {
                    self.reload(cx);
                }
            }
            Err(e) => {
                self.loading = false;
                self.apply_listing(Err(e), cx);
            }
        }
    }

    /// Rebuilds rows and restores selection and cursor after any change to
    /// the entries, the filter or the hidden-files flag.
    pub(super) fn after_rebuild(
        &mut self,
        cursor_name: Option<String>,
        fallback_row: Option<usize>,
        select_first: bool,
        reveal: bool,
        fresh: bool,
        cx: &mut Context<Self>,
    ) {
        let goal = self.rebuild_goal(cursor_name, fallback_row, select_first, reveal, fresh);
        self.start_rebuild(goal, cx);
    }

    /// Collects what the next rebuild has to do, including what one still in
    /// flight had to; that one is dropped.
    pub(super) fn rebuild_goal(
        &mut self,
        cursor_name: Option<String>,
        fallback_row: Option<usize>,
        select_first: bool,
        reveal: bool,
        fresh: bool,
    ) -> RebuildGoal {
        let seen = self.cursor_mark();
        let mut goal =
            RebuildGoal { cursor_name, fallback_row, select_first, reveal, fresh, seen, moved: false };
        if let Some(job) = self._rebuild_task.take() {
            goal.supersede(job.goal);
        }
        goal
    }

    /// The cursor as the user sees it now.
    pub(super) fn cursor_mark(&self) -> CursorMark {
        // Not `cursor_entry`: a watcher patch empties `view` for a moment.
        let l = &self.listing;
        let entry = self.cursor.and_then(|r| l.rows.get(r)).and_then(|&i| l.view.get(i));
        CursorMark { key: entry.map(|e| e.key()), row: self.cursor, sel_rev: self.sel_rev }
    }

    pub(super) fn start_rebuild(&mut self, mut goal: RebuildGoal, cx: &mut Context<Self>) {
        self.rebuild_rev = self.rebuild_rev.wrapping_add(1);
        self.rows_lag = false;
        let tags = self.tag_store_for_filter(cx);
        if self.listing.entries.len() < ASYNC_REBUILD_MIN {
            self._rebuild_task = None;
            goal.settle(self.cursor_mark());
            self.listing.rebuild_with(self.freeze_order, &self.path, tags);
            self.finish_rebuild(goal, cx);
            return;
        }
        // Big folder: sort on a worker; the rows on screen stay until then.
        let rev = self.rebuild_rev;
        let input = self.listing.input(self.freeze_order, &self.path, tags);
        let task = cx.spawn(async move |this, cx| {
            let out = cx.background_spawn(async move { compute_rows(input) }).await;
            let _ = this.update(cx, |this, cx| {
                // A newer rebuild was asked for: this result is stale.
                if this.rebuild_rev != rev {
                    return;
                }
                let Some(RebuildJob { mut goal, .. }) = this._rebuild_task.take() else { return };
                // The old rows stayed usable meanwhile: keep the cursor where
                // the user has moved it.
                goal.settle(this.cursor_mark());
                this.listing.apply(out);
                this.finish_rebuild(goal, cx);
                if this.rows_lag {
                    let keep = this.cursor_entry().map(|e| e.key());
                    this.after_rebuild(keep, None, false, false, false, cx);
                }
            });
        });
        self._rebuild_task = Some(RebuildJob { goal, waiting: false, _task: task });
    }

    /// Search hits were added. They come faster than a long list is sorted, so
    /// a sort in flight is let to finish: starting over with every batch would
    /// leave the rows on screen unchanged until the search ends.
    pub(super) fn after_more_entries(&mut self, keep: Option<String>, cx: &mut Context<Self>) {
        if self._rebuild_task.as_ref().is_some_and(|job| !job.waiting) {
            self.rows_lag = true;
        } else {
            self.after_rebuild(keep, None, false, false, false, cx);
        }
    }

    /// Starts the rebuild after `delay`, unless another one comes first.
    pub(super) fn rebuild_later(&mut self, goal: RebuildGoal, delay: Duration, cx: &mut Context<Self>) {
        self.rebuild_rev = self.rebuild_rev.wrapping_add(1);
        let rev = self.rebuild_rev;
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                if this.rebuild_rev == rev {
                    this.flush_filter(cx);
                }
            });
        });
        self._rebuild_task = Some(RebuildJob { goal, waiting: true, _task: task });
    }

    /// The folder's first rows are still being sorted: nothing to show yet,
    /// which does not mean that the folder is empty.
    pub(super) fn first_rows_pending(&self) -> bool {
        self._rebuild_task.is_some() && self.listing.view.is_empty() && !self.listing.entries.is_empty()
    }

    /// Restores selection and cursor on freshly rebuilt rows.
    pub(super) fn finish_rebuild(&mut self, goal: RebuildGoal, cx: &mut Context<Self>) {
        let RebuildGoal { cursor_name, fallback_row, select_first, reveal, fresh, moved, .. } = goal;
        if self.listing.group == Group::None
            && let Some((canon, desc)) = self.prop_sort.clone()
        {
            let prop_cols = crate::prop_chooser::active_columns(cx);
            self.listing.apply_prop_sort(&canon, desc, &prop_cols, &self.prop_cache, &self.path);
        }
        self.rows_rev = self.rows_rev.wrapping_add(1);
        // Selection keys are names, or full paths for search results: the
        // index of the rows has them all already.
        let index = &self.listing.row_index;
        self.selected.retain(|key| index.contains_key(key) && key != PARENT_ROW_NAME);
        if self.inline_rename.as_ref().is_some_and(|r| {
            !crate::util::path_eq(&self.path, &r.dir) || (!self.loading && !index.contains_key(&r.key))
        }) {
            self.drop_inline_rename(cx);
        }

        let count = self.listing.rows.len();
        let found = cursor_name.and_then(|name| self.listing.row_of(&name));
        let kept = found.or_else(|| fallback_row.map(|r| r.min(count.saturating_sub(1))));
        let mut row = kept.or(select_first.then_some(0)).filter(|_| count > 0);
        // Never park the fresh cursor on the synthetic ".." row: the first
        // real item is what the user expects to work with after opening.
        if found.is_none()
            && let Some(r) = row
            && self.listing.entry(r).is_some_and(is_parent_entry)
        {
            row = (r + 1 < count).then_some(r + 1);
        }
        // Keep the user's selection as is (also an empty one) unless the cursor
        // entry is gone (deleted, filtered out) or a folder was just opened.
        // What the user selected while the rows were being sorted also stays.
        let picked = moved && !self.selected.is_empty();
        let reset = !picked && (found.is_none() || (fresh && self.selected.is_empty()));
        // A Shift range starts at the cursor's item, wherever its row is now.
        let anchored = self.anchor == self.cursor;
        self.cursor = row;
        if reset || anchored || self.anchor.is_none_or(|a| a >= count) {
            self.anchor = row;
        }
        if let Some(r) = row {
            if reset {
                self.selected.clear();
                // A folder just opened: the cursor waits on the first row
                // without selecting it.
                if kept.is_some()
                    && let Some(e) = self.listing.entry(r)
                    && !is_parent_entry(e)
                {
                    self.selected.insert(e.key());
                }
                self.cursor_shown = !self.selected.is_empty();
            }
            // Skip auto-reveal when spring-back is about to restore the saved
            // scroll offset so GPUI does not queue a competing `scroll_to_item`.
            let restoring_spring = self
                .pending_spring_restore
                .as_ref()
                .is_some_and(|sr| sr.load_gen == self.load_gen && crate::util::path_eq(&sr.dir, &self.path));
            // The first row of the listing is not the top of a timeline.
            if !restoring_spring && reveal && (self.cursor_shown || !self.in_timeline()) {
                self.reveal_row(r, cx);
            }
        }
        if self.pending_spring_restore.is_some() {
            self.apply_pending_spring_restore(cx);
        }
        self.refresh_sel_stats();
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    /// Remembers a multi-selection that is about to be collapsed so the inline
    /// pill can bring it back.
    pub(super) fn remember_selection_before_collapse(&mut self) {
        let paths = self.selected_paths();
        if paths.len() >= 2 {
            let keys: HashSet<String> = paths.iter().map(|p| crate::util::path_key(p)).collect();
            self.last_dropped_selection = Some((self.path.clone(), paths, keys));
            self.restorable_cache.set(None);
        }
    }

    /// Number of currently visible items of the last dropped multi-selection.
    /// Cached by `rows_rev` so `render()` stays O(1) and in-place edits or
    /// filter changes always invalidate the cached count.
    pub fn restorable_selection_count(&self) -> usize {
        let Some((dir, _, keys)) = &self.last_dropped_selection else { return 0 };
        if !crate::util::path_eq(dir, &self.path) {
            return 0;
        }
        if let Some((rev, count)) = self.restorable_cache.get()
            && rev == self.rows_rev
        {
            return count;
        }
        let count = self
            .listing
            .rows
            .iter()
            .filter_map(|&idx| self.listing.view.get(idx))
            .filter(|e| !is_parent_entry(e) && keys.contains(&crate::util::path_key(&self.entry_path(e))))
            .count();
        self.restorable_cache.set(Some((self.rows_rev, count)));
        count
    }

    /// Re-selects every still-present item of the last dropped multi-selection.
    pub fn restore_dropped_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((dir, paths, _)) = self.last_dropped_selection.take() else { return false };
        self.restorable_cache.set(None);
        if !crate::util::path_eq(&dir, &self.path) {
            return false;
        }
        let restored = self.restore_paths_into_selection(&paths);
        if restored > 0 {
            cx.emit(PaneEvent::SelectionChanged);
            cx.notify();
            true
        } else {
            cx.notify();
            false
        }
    }

    /// Selects the listing entries matching `paths`, putting cursor/anchor on
    /// the first one. Runs in O(N + M) using a normalized `path_key` set.
    fn restore_paths_into_selection(&mut self, paths: &[PathBuf]) -> usize {
        if paths.is_empty() {
            return 0;
        }
        let wanted: HashSet<String> = paths.iter().map(|p| crate::util::path_key(p)).collect();
        let rows: Vec<(usize, String)> = self
            .listing
            .view
            .iter()
            .filter(|e| !is_parent_entry(e))
            .filter(|e| wanted.contains(&crate::util::path_key(&self.entry_path(e))))
            .filter_map(|e| {
                let key = e.key();
                self.listing.row_index.get(&key).map(|&row| (row, key))
            })
            .collect();
        if rows.is_empty() {
            return 0;
        }
        let first = rows.iter().map(|(row, _)| *row).min().unwrap_or(0);
        self.selected = rows.into_iter().map(|(_, key)| key).collect();
        self.cursor = Some(first);
        self.anchor = Some(first);
        self.cursor_shown = true;
        self.refresh_sel_stats();
        self.selected.len()
    }

    pub(super) fn apply_pending_spring_restore(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(restore) = self.pending_spring_restore.take() else { return false };
        if restore.load_gen != self.load_gen || !crate::util::path_eq(&restore.dir, &self.path) {
            return false;
        }
        let restored = self.restore_paths_into_selection(&restore.selected_paths);
        let handle = self.scroll.0.borrow().base_handle.clone();
        handle.set_offset(restore.scroll_offset);
        if restored > 0 {
            cx.emit(PaneEvent::SelectionChanged);
        }
        true
    }
}
