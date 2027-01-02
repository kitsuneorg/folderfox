//! Row and grid cell rendering, name elements.

use super::*;

impl FilePane {
    /// The image shown for an entry in tile and icon views: a thumbnail when
    /// there is one, else a large icon.
    /// The thumbnail of `e`, if it has one and it is loaded (else it is asked for).
    pub(super) fn thumb(&self, e: &Entry, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        let path = self.entry_path(e);
        let kind = fs::Category::of(e);
        let image = !e.is_dir && kind == fs::Category::Image;
        let video = !e.is_dir && kind == fs::Category::Video;
        // Cloud items: only images get a (downloaded) thumbnail, and videos
        // where the service makes one; folders and other files keep their
        // icons, no shell request for a cloud address.
        let want = if crate::cloud_vfs::is_cloud(&path) {
            image || (video && crate::cloud_vfs::has_previews(&path))
        } else {
            cfg!(windows)
                || image
                || (!e.is_dir && crate::preview::has_worker_thumbnail(&path))
                || (video && self.in_timeline())
        };
        if !want {
            return None;
        }
        let cache = crate::preview::ThumbCache::global(cx);
        cache.update(cx, |c, cx| c.get(path, e.modified, cx))
    }

    fn big_visual(&self, e: &Entry, size: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let thumb = self.thumb(e, cx);
        let theme = cx.theme();
        let color = if e.is_dir { theme.primary } else { theme.muted_foreground };
        match thumb {
            Some(image) => img(image).max_w(size).max_h(size).object_fit(ObjectFit::Contain).into_any_element(),
            None => {
                let key = icons::key_for(e.dir().unwrap_or(&self.path), e);
                match icons::pack_icon(key, size * 0.8, cx) {
                    Some(icon) => icon,
                    None => icons::stock_asset_icon(icons::entry_fallback_icon(e))
                        .size(size * 0.7)
                        .text_color(color)
                        .into_any_element(),
                }
            }
        }
    }

    pub(super) fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let _part = crate::perf::part("rows");
        let measured = f32::from(self.scroll.0.borrow().base_handle.bounds().size.width);
        if (measured - self.list_w.get()).abs() > 0.5 {
            cx.notify();
        }
        let focused = self.focus_handle.is_focused(window);
        // Latched: a mouse move alone does not hide the outline, a click does.
        self.keyboard_focus |= window.last_input_was_keyboard();
        let keyboard_focus = self.keyboard_focus;
        let theme = cx.theme();
        let (muted, primary) = (theme.muted_foreground, theme.primary);
        let design = crate::design::resolve::ResolvedDesign::get(cx);
        let selection_style = design.selection_style;
        let indicator = selection_style == crate::design::style::SelectionStyle::Indicator;
        let (active, active_border, hover) =
            (theme.list_active, theme.list_active_border, theme.list_hover);
        // With the indicator bar marking it, the selection fill stays neutral
        // here; other lists have no bar and keep the tinted `list_active`.
        let active = if indicator { hover } else { active };
        // The other side of two panes keeps its selection in a neutral surface
        // without the accent edge: only one side reads as the F5/F6 source.
        let side_active = self.side_active;
        let (active, active_border) =
            if side_active { (active, active_border) } else { (theme.secondary.opacity(0.75), theme.border) };
        let (active_fg, active_muted) = crate::glass::selection_ink(theme.background, active, theme.foreground, muted);
        let drop_bg = theme.drag_border;
        let k = crate::ui::scale();
        // Muted in the other pane: the accent marks the F5/F6 source only.
        let indicator_color = if side_active { primary } else { muted };
        let indicator_radius = px(design.radius.min(8.));
        let level = self.level();
        let cols = self.columns(cx);
        let shown = self.shown_cols(cx);
        // Next to the columns of the parent folders only the names fit.
        let only_names = self.special == Some(ViewMode::Columns);
        let name_w = if only_names { None } else { self.name_col_w(&cols, shown, cx) };
        let order = if only_names { Vec::new() } else { cols.order_all().to_vec() };
        let selection = self.selected_paths_arc();
        let general_cfg = cx.try_global::<crate::settings::General>().cloned();
        let show_targets = general_cfg.as_ref().is_some_and(|g| g.show_link_targets);
        let zebra_rows = general_cfg.as_ref().is_some_and(|g| g.ui.zebra_rows);
        let grid_hide_labels = general_cfg.as_ref().is_some_and(|g| g.ui.grid_hide_labels);
        let zebra_bg = theme.foreground.opacity(0.035);

        if level.kind != ViewKind::Details {
            let cell_w = px(level.cell_w);
            let cell_h = if level.kind == ViewKind::List { px(self.row_height()) } else { px(level.cell_h) };
            let visual = px(level.visual);
            let hide_labels = grid_hide_labels && level.kind == ViewKind::Icons;
            let lines = self.lines.clone();
            return range
                .filter_map(|line| match lines.get(line)? {
                    Line::Header(g) => self.render_group_header(line, *g, cell_h, cx),
                    Line::Items(a, b) => {
                        let mut row_el = h_flex().id(("line", line)).h(cell_h).gap_1();
                        for disp in *a..*b {
                            let Some(Disp::Item(row)) = self.listing.display.get(disp).copied() else { continue };
                            let Some(e) = self.listing.entry(row).cloned() else { continue };
                            let selected = self.selected.contains(e.key_ref().as_ref());
                            let muted = if selected { active_muted } else { muted };
                            let is_cursor = focused && self.cursor_shown && self.cursor == Some(row);
                            let mark = self.mark_color(&e, cx);
                            let badge = self.git_badge(&e, cx);
                            let lock = lock_badge(&e, muted);
                            let ignored = self.git_ignored(&e);
                            let cut = self.is_cut(&e, cx);
                            let size_text = self.size_label(&e);
                            let pic = self.big_visual(&e, visual, cx);
                            let entry_full = self.entry_path(&e);
                            let spring_frac = if e.is_dir { self.spring_progress_for(&entry_full) } else { None };
                            let tag_dots = crate::tags::tags_of(&entry_full, cx);
                            let dimmed = self
                                .hovered_tag
                                .as_ref()
                                .is_some_and(|id| !tag_dots.iter().any(|t| t.id == *id));
                            let inline_state = self.inline_rename.as_ref().filter(|r| r.key == e.name).map(|r| r.input.clone());
                            let zebra_here = zebra_rows && level.kind == ViewKind::List && line % 2 == 1;
                            let base = div()
                                .id(("cell", row))
                                .role(Role::ListItem)
                                .aria_label(e.name.clone())
                                .aria_selected(selected)
                                .when(is_cursor, |d| d.aria_active_descendant())
                                .w(cell_w)
                                .h(cell_h)
                                .flex_shrink_0()
                                .p_1()
                                .rounded_md()
                                .border_1()
                                .border_color(if is_cursor && !indicator { active_border } else { transparent_black() })
                                .when(indicator, |d| {
                                    let fill = if selected { Some(active) } else { mark.map(|c| c.opacity(0.16)) };
                                    let fill = fill.or(zebra_here.then_some(zebra_bg));
                                    let ring = (is_cursor && keyboard_focus).then_some(active_border);
                                    let hover = (!selected).then_some(hover);
                                    d.rounded(indicator_radius)
                                        .group(ROW_GROUP)
                                        .child(inset_fill(fill, hover, ring, indicator_radius))
                                })
                                .when(selected && indicator, |d| d.child(selection_indicator(indicator_color)))
                                .when(!selected && zebra_here && !indicator, |d| d.bg(zebra_bg))
                                .when_some(mark.filter(|_| !indicator), |d, c| d.bg(c.opacity(0.16)))
                                .when(selected, |d| match selection_style {
                                    crate::design::style::SelectionStyle::Fill => {
                                        d.bg(active).text_color(active_fg)
                                    }
                                    crate::design::style::SelectionStyle::Outline => d
                                        .bg(active.opacity(0.45))
                                        .text_color(active_fg)
                                        .border_1()
                                        .border_color(primary)
                                        .rounded(px(design.radius.min(8.))),
                                    crate::design::style::SelectionStyle::LeftBar => d
                                        .bg(active.opacity(0.55))
                                        .text_color(active_fg)
                                        .border_t_0()
                                        .border_r_0()
                                        .border_b_0()
                                        .border_l_2()
                                        .border_color(primary),
                                    crate::design::style::SelectionStyle::Pill => {
                                        let pill = if matches!(level.kind, ViewKind::Tiles | ViewKind::Icons) {
                                            d.rounded(px(design.radius.max(8.)))
                                        } else {
                                            d.rounded_full()
                                        };
                                        pill.bg(active).text_color(active_fg)
                                    }
                                    // The fill is the inset child above.
                                    crate::design::style::SelectionStyle::Indicator => d.text_color(active_fg),
                                })
                                .when(!selected && !indicator, |d| d.hover(move |s| s.bg(hover)))
                                .when(e.hidden, |d| d.opacity(0.55))
                                .when(ignored, |d| d.opacity(0.5))
                                .when(cut, |d| d.opacity(0.45))
                                .when(dimmed, |d| d.opacity(0.32))
                                .relative()
                                .overflow_hidden()
                                .when_some(spring_frac, |d, frac| {
                                    d.child(
                                        div()
                                            .absolute()
                                            .bottom_0()
                                            .left_0()
                                            .h(px(2.))
                                            .w(relative(frac))
                                            .rounded_full()
                                            .bg(primary),
                                    )
                                });
                            let base = if hide_labels {
                                let tip: SharedString = e.name.clone().into();
                                base.tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                                })
                            } else {
                                base
                            };
                            let cell = if level.kind == ViewKind::List {
                                base.flex().flex_row().items_center().gap_2().px_2().py_0()
                                    .child(div().size(visual).flex_shrink_0().flex().items_center().justify_center().child(pic))
                                    .child(match inline_state.clone() {
                                        Some(state) => self.inline_input_el(&state, cx),
                                        None => name_el(&e, false, true, cx).into_any_element(),
                                    })
                                    .children(lock)
                                    .children(badge)
                            } else if level.kind == ViewKind::Tiles {
                                base.flex().flex_row().items_center().gap_2().child(
                                    div().size(visual).flex_shrink_0().flex().items_center().justify_center().child(pic),
                                )
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .child(
                                            h_flex()
                                                .gap_1()
                                                .child(name_el(&e, show_targets, true, cx).text_size(crate::ui::s(LIST_TEXT * 0.875)))
                                                .children(lock)
                                                .children(badge),
                                        )
                                        .child(div().text_size(crate::ui::s(LIST_SMALL)).text_color(muted).truncate().child(e.type_label()))
                                        .child(div().text_size(crate::ui::s(LIST_SMALL)).text_color(muted).child(size_text)),
                                )
                            } else if hide_labels {
                                base.flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .child(div().size(visual).flex_shrink_0().flex().items_end().justify_center().child(pic))
                            } else {
                                let show_ext = general_cfg.as_ref().is_none_or(|g| g.show_extensions);
                                let cut_middle = general_cfg.as_ref().is_none_or(|g| g.cut_names_in_middle);
                                let label_str = {
                                    let shown = e.shown(show_ext);
                                    let full = if e.link { format!("↪ {shown}") } else { shown.to_owned() };
                                    let budget = ((level.cell_w / crate::ui::scale() / 6.5) * 2.0).max(16.0) as usize;
                                    let chars: Vec<char> = full.chars().collect();
                                    if chars.len() > budget {
                                        if cut_middle {
                                            let tail = (budget / 3).max(5);
                                            let head = budget.saturating_sub(tail + 1);
                                            let a: String = chars[..head].iter().collect();
                                            let b: String = chars[chars.len() - tail..].iter().collect();
                                            format!("{a}…{b}")
                                        } else {
                                            let a: String = chars[..budget.saturating_sub(1)].iter().collect();
                                            format!("{a}…")
                                        }
                                    } else {
                                        full
                                    }
                                };
                                base.flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_1()
                                    .child(div().size(visual).flex_shrink_0().flex().items_end().justify_center().child(pic))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .justify_center()
                                            .items_start()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .h(crate::ui::s(30.))
                                                    .overflow_hidden()
                                                    .text_size(crate::ui::s(LIST_SMALL))
                                                    .line_height(crate::ui::s(15.))
                                                    .text_center()
                                                    .when(e.broken, |d| d.text_color(cx.theme().danger))
                                                    .child(label_str),
                                            )
                                            .children(lock),
                                    )
                            };
                            row_el = row_el.child(self.item_handlers(cell, row, &e, selected, &selection, drop_bg, true, cx));
                        }
                        Some(row_el.into_any_element())
                    }
                })
                .collect();
        }

        let row_h = px(self.row_height());
        let full_row = Self::details_row_fills_width(name_w);
        let prop_cols = if only_names { Vec::new() } else { crate::prop_chooser::active_columns(cx) };
        if !prop_cols.is_empty() {
            let canonicals: Vec<String> = prop_cols.iter().map(|c| c.canonical.clone()).collect();
            let plugin_prefs = general_cfg.as_ref().map(|g| g.plugins.clone()).unwrap_or_default();
            let cache_key = (canonicals.clone(), plugin_prefs.clone(), crate::plugins::list_generation());
            if self.prop_cache_key != cache_key {
                self.prop_cache.clear();
                self.prop_pending.clear();
                self.prop_cache_key = cache_key.clone();
            }
            let mut to_fetch: Vec<PathBuf> = Vec::new();
            for d in range.clone() {
                if let Some(Disp::Item(row)) = self.listing.display.get(d).copied()
                    && let Some(e) = self.listing.entry(row)
                    && !e.is_dir
                {
                    let fp = self.entry_path(e);
                    if !self.prop_cache.contains_key(&fp) && self.prop_pending.insert(fp.clone()) {
                        to_fetch.push(fp);
                    }
                }
            }
            if !to_fetch.is_empty() {
                let has_plugin_cols = canonicals.iter().any(|c| c.starts_with("plugin:"));
                let has_builtin_cols = canonicals.iter().any(|c| !c.starts_with("plugin:"));
                cx.spawn(async move |this, cx| {
                    let fetched: Vec<(PathBuf, Vec<folderfox_core::propcols::PropValue>)> = cx
                        .background_spawn(async move {
                            let plugin_vals = if has_plugin_cols {
                                crate::plugins::request_columns(&to_fetch, &canonicals, &plugin_prefs)
                            } else {
                                HashMap::new()
                            };
                            to_fetch
                                .into_iter()
                                .map(|p| {
                                    let mut vals = if has_builtin_cols {
                                        #[cfg(windows)]
                                        {
                                            folderfox_win::propcols::read_file_properties(&p, &canonicals)
                                        }
                                        #[cfg(not(windows))]
                                        {
                                            crate::portable_props::read_portable_properties(&p, &canonicals)
                                        }
                                    } else {
                                        vec![folderfox_core::propcols::PropValue::Empty; canonicals.len()]
                                    };
                                    if let Some(pairs) = plugin_vals.get(&p) {
                                        for (idx, canon) in canonicals.iter().enumerate() {
                                            if let Some((_, v)) = pairs.iter().find(|(k, _)| k == canon)
                                                && idx < vals.len()
                                            {
                                                vals[idx] = folderfox_core::propcols::PropValue::Text(v.clone());
                                            }
                                        }
                                    }
                                    (p, vals)
                                })
                                .collect()
                        })
                        .await;
                    let _ = this.update(cx, |pane, cx| {
                        if pane.prop_cache_key != cache_key {
                            return;
                        }
                        const MAX_PROP_CACHE: usize = 6_000;
                        if pane.prop_cache.len().saturating_add(fetched.len()) > MAX_PROP_CACHE {
                            pane.prop_cache.clear();
                        }
                        for (p, vals) in fetched {
                            pane.prop_pending.remove(&p);
                            pane.prop_cache.insert(p, vals);
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        let hover_cards = general_cfg.as_ref().is_none_or(|g| g.ui.hover_cards);
        let show_ext = general_cfg.as_ref().is_none_or(|g| g.show_extensions);
        let show_checkboxes = general_cfg.as_ref().is_some_and(|g| g.selection_checkboxes);
        let middle_cut = general_cfg.as_ref().is_none_or(|g| g.cut_names_in_middle);
        let name_budget_chars = if middle_cut {
            let col_px = name_w.unwrap_or_else(|| cols.width(COL_NAME)) * k;
            ((col_px - crate::ui::sf(44.)).max(96.) / crate::ui::sf(7.4)).clamp(18., 96.) as usize
        } else {
            0
        };
        let visible_disambig: Vec<Option<String>> = if middle_cut {
            let names: Vec<Option<String>> = range
                .clone()
                .map(|d| match self.listing.display.get(d).copied()? {
                    Disp::Item(r) => self.listing.entry(r).map(|e| e.shown(show_ext).to_string()),
                    Disp::Header(_) => None,
                })
                .collect();
            let refs: Vec<&str> = names.iter().filter_map(|n| n.as_deref()).collect();
            let map = disambiguate_middle_slice(&refs, name_budget_chars);
            let mut next = map.into_iter();
            names
                .into_iter()
                .map(|n| if n.is_some() { next.next().flatten() } else { None })
                .collect()
        } else {
            Vec::new()
        };
        let range_start = range.start;

        range
            .filter_map(|d| {
                let row = match *self.listing.display.get(d)? {
                    Disp::Item(row) => row,
                    Disp::Header(g) => return self.render_group_header(d, g, row_h, cx),
                };
                let e = self.listing.entry(row)?.clone();
                let entry_full = self.entry_path(&e);
                let spring_frac = if e.is_dir { self.spring_progress_for(&entry_full) } else { None };
                let snippet = self.search_snippets.get(&entry_full).cloned();
                let tag_dots = crate::tags::tags_of(&entry_full, cx);
                let dimmed = self
                    .hovered_tag
                    .as_ref()
                    .is_some_and(|id| !tag_dots.iter().any(|t| t.id == *id));
                let inline_state = self.inline_rename.as_ref().filter(|r| r.key == e.name).map(|r| r.input.clone());
                let prop_vals = self.prop_cache.get(&entry_full).cloned();
                let selected = self.selected.contains(e.key_ref().as_ref());
                let muted = if selected { active_muted } else { muted };
                let is_cursor = focused && self.cursor_shown && self.cursor == Some(row);
                let mark = self.mark_color(&e, cx);
                let badge = self.git_badge(&e, cx);
                let lock = lock_badge(&e, muted);
                let ignored = self.git_ignored(&e);
                let cut = self.is_cut(&e, cx);
                let size_text = self.size_label(&e);
                let icon = if level.visual > crate::ui::sf(18.) {
                    self.big_visual(&e, px(level.visual), cx)
                } else {
                    icons::entry_icon_sized(
                        e.dir().unwrap_or(&self.path),
                        &e,
                        primary,
                        muted,
                        crate::ui::s(LIST_ICON),
                        cx,
                    )
                };
                let cell = |c: usize| div().w(px(cols.width(c) * k)).flex_shrink_0().px_2().truncate();
                // When HoverCard is enabled, it already renders the full wrapped name;
                // only attach the single-line tooltip when HoverCard is turned off.
                let long_name = (!hover_cards && e.name.chars().count() > 32).then(|| SharedString::from(e.name.clone()));
                let disambig = if middle_cut {
                    visible_disambig.get(d.saturating_sub(range_start)).and_then(|s| s.as_deref())
                } else {
                    None
                };
                let mono = cx.theme().mono_font_family.clone();
                let zebra_here = zebra_rows && d % 2 == 1;
                let multi_line = snippet.is_some();
                let el = h_flex()
                    .id(("row", row))
                    // For screen readers: an item named by the file, its
                    // selection, and the cursor row as the focused one.
                    .role(Role::ListItem)
                    .aria_label(e.name.clone())
                    .aria_selected(selected)
                    .when(is_cursor, |d| d.aria_active_descendant())
                    .when_some(long_name, |d, name| {
                        d.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(name.clone()).build(window, cx))
                    })
                    .when(full_row, |d| d.w_full())
                    .when(!full_row, |d| d.flex_shrink_0())
                    .h(row_h)
                    .relative()
                    .px_1()
                    .rounded_sm()
                    .when(indicator, |d| d.rounded(indicator_radius))
                    .border_1()
                    .border_color(if is_cursor && side_active && !indicator {
                        active_border.opacity(0.85)
                    } else if selected && !indicator {
                        active_border.opacity(if side_active { 0.45 } else { 0.25 })
                    } else {
                        transparent_black()
                    })
                    .when(!selected && zebra_here && !indicator, |d| d.bg(zebra_bg))
                    .when_some(mark.filter(|_| !indicator), |d, c| d.bg(c.opacity(0.16)))
                    .when(selected, |d| match selection_style {
                        crate::design::style::SelectionStyle::Fill => d.bg(active).text_color(active_fg),
                        crate::design::style::SelectionStyle::Outline => d
                            .bg(active.opacity(0.45))
                            .text_color(active_fg)
                            .border_1()
                            .border_color(primary)
                            .rounded(px(design.radius.min(8.))),
                        crate::design::style::SelectionStyle::LeftBar => d
                            .bg(active.opacity(0.55))
                            .text_color(active_fg)
                            .border_t_0()
                            .border_r_0()
                            .border_b_0()
                            .border_l_2()
                            .border_color(primary),
                        crate::design::style::SelectionStyle::Pill => {
                            let pill = if multi_line {
                                d.rounded(px(design.radius.max(8.)))
                            } else {
                                d.rounded_full()
                            };
                            pill.bg(active).text_color(active_fg).mx_1()
                        }
                        // The fill is the inset child below.
                        crate::design::style::SelectionStyle::Indicator => d.text_color(active_fg),
                    })
                    .when(indicator, |d| {
                        let fill = if selected { Some(active) } else { mark.map(|c| c.opacity(0.16)) };
                        let fill = fill.or(zebra_here.then_some(zebra_bg));
                        let ring = (is_cursor && side_active && keyboard_focus).then(|| active_border.opacity(0.85));
                        let hover = (!selected).then_some(hover);
                        d.group(ROW_GROUP).child(inset_fill(fill, hover, ring, indicator_radius))
                    })
                    .when(selected && indicator, |d| d.child(selection_indicator(indicator_color)))
                    .when(!selected && !indicator, |d| d.hover(move |s| s.bg(hover)))
                    .when(e.hidden, |d| d.opacity(0.55))
                    .when(ignored, |d| d.opacity(0.5))
                    .when(cut, |d| d.opacity(0.45))
                    .when(dimmed, |d| d.opacity(0.32))
                    .child(
                        h_flex()
                            .map(|d| match name_w {
                                Some(w) => d.w(px(w * k)).flex_shrink_0(),
                                None => d.flex_1().min_w(px(cols.width(COL_NAME) * k)),
                            })
                            .px_2()
                            .gap_2()
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .id(("name", row))
                                    .min_w_0()
                                    .gap_2()
                                    .overflow_hidden()
                                    .when(snippet.is_some() || inline_state.is_some(), |d| d.flex_1().items_center())
                                    .when(show_checkboxes && !is_parent_entry(&e), |d| {
                                        d.child(
                                            div()
                                                .id(("row-chk-wrap", row))
                                                .flex()
                                                .items_center()
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_row(row, cx);
                                                }))
                                                .child(
                                                    gpui_kit::component::checkbox::Checkbox::new(("row-chk", row))
                                                        .checked(selected)
                                                        .accessibility_label(e.name.clone()),
                                                ),
                                        )
                                    })
                                    .child(icon)
                                    .child(match inline_state.clone() {
                                        Some(state) => self.inline_input_el(&state, cx),
                                        None => {
                                            let name =
                                                name_el_with(&e, disambig, show_targets, true, cx);
                                            match snippet {
                                                Some((line_no, text)) => v_flex()
                                                    .min_w_0()
                                                    .flex_1()
                                                    .overflow_hidden()
                                                    .child(name)
                                                    .child(
                                                        div()
                                                            .text_size(crate::ui::s(11.))
                                                            .line_height(crate::ui::s(13.))
                                                            .text_color(muted)
                                                            .truncate()
                                                            .child(format!("L{line_no}: {text}")),
                                                    )
                                                    .into_any_element(),
                                                None => name.into_any_element(),
                                            }
                                        }
                                    })
                                    .children(lock),
                            )
                            .children(tag_dots.into_iter().enumerate().map(|(ti, t)| {
                                let rgb = u32::from_str_radix(&t.color, 16).unwrap_or(0x3b82f6);
                                let hover_id = t.id.clone();
                                let click_id = t.id.clone();
                                div()
                                    .id(("tag-dot", row.wrapping_mul(64).wrapping_add(ti)))
                                    .w(crate::ui::s(8.))
                                    .h(crate::ui::s(8.))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(gpui_kit::rgb(rgb))
                                    .cursor_pointer()
                                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                        if *hovered {
                                            this.hovered_tag = Some(hover_id.clone());
                                        } else if this.hovered_tag.as_deref() == Some(hover_id.as_str()) {
                                            this.hovered_tag = None;
                                        }
                                        cx.notify();
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_: &mut Self, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
                                    )
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.hovered_tag = None;
                                        this.toggle_tag_filter(&click_id, window, cx);
                                    }))
                            }))
                            .children(
                                crate::file_progress::has_any()
                                    .then(|| crate::file_progress::state_of(&entry_full))
                                    .flatten()
                                    .map(|st| crate::file_progress::badge_element(st, cx.theme())),
                            )
                            .children(badge),
                    )
                    .children(order.iter().copied().filter(|c| shown[*c]).map(|c| {
                        let text: SharedString = match c {
                            COL_MODIFIED => fs::format_time(e.modified).into(),
                            COL_TYPE => match e.dir() {
                                // Search results show where they are.
                                Some(dir) => dir.to_string_lossy().into_owned().into(),
                                None => e.type_label().into(),
                            },
                            COL_LINK_TARGET => e
                                .target()
                                .filter(|_| e.link)
                                .map(|t| t.display().to_string())
                                .unwrap_or_default()
                                .into(),
                            COL_CLOUD_STATUS => fs::cloud_sync_label(e.sync_state).into(),
                            _ => size_text.clone().into(),
                        };
                        cell(c)
                            .when(c == COL_SIZE, |d| d.text_right())
                            .when(c == COL_SIZE || c == COL_MODIFIED, |d| d.font_family(mono.clone()))
                            .text_color(muted)
                            .child(text)
                    }))
                    .children(prop_cols.iter().enumerate().map(|(pi, col)| {
                        let text = prop_vals
                            .as_ref()
                            .and_then(|v| v.get(pi))
                            .map(|v| v.display().to_string())
                            .unwrap_or_default();
                        div().w(crate::ui::s(col.width)).flex_shrink_0().px_2().truncate().text_color(muted).child(text)
                    }))
                    .when_some(spring_frac, |d, frac| {
                        d.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left_0()
                                .h(px(2.))
                                .w(relative(frac))
                                .rounded_full()
                                .bg(primary),
                        )
                    });
                let row_el = self.item_handlers(el, row, &e, selected, &selection, drop_bg, true, cx);
                Some(h_flex().w_full().h(row_h).child(row_el).into_any_element())
            })
            .collect()
    }

    /// Whether a Details row stretches across the pane (name column fills
    /// the space) instead of shrinking to its visible fixed-width columns.
    pub(super) fn details_row_fills_width(name_w: Option<f32>) -> bool {
        name_w.is_none()
    }

    /// Invalidates the cached grid line layout immediately (e.g. when clearing rows on navigation).
    pub(super) fn invalidate_lines(&mut self) {
        self.rows_rev = self.rows_rev.wrapping_add(1);
        self.lines = Arc::from([]);
        self.lines_key = (u64::MAX, 0, 0);
        self.row_line.clear();
    }

    /// Splits the display into grid lines of `cols` cells; headers get a line
    /// of their own. Cached by `(rows_rev, display.len(), cols)` so repaints never rebuild O(N).
    pub(super) fn build_lines(&mut self, cols: usize) {
        let cols = cols.max(1);
        let key = (self.rows_rev, self.listing.display.len(), cols);
        if self.lines_key == key {
            return;
        }
        self.cols = cols;
        self.lines_key = key;
        let display = &self.listing.display;
        let mut lines = Vec::with_capacity(display.len() / cols + 1);
        self.row_line.clear();
        self.row_line.reserve(self.listing.rows.len());
        let mut i = 0;
        while i < display.len() {
            match display[i] {
                Disp::Header(g) => {
                    lines.push(Line::Header(g));
                    i += 1;
                }
                Disp::Item(_) => {
                    let start = i;
                    while i < display.len() && i - start < self.cols && matches!(display[i], Disp::Item(_)) {
                        self.row_line.push(lines.len());
                        i += 1;
                    }
                    lines.push(Line::Items(start, i));
                }
            }
        }
        self.lines = Arc::from(lines);
    }

    /// The line to scroll to for a row, in the current view.
    pub(super) fn line_of(&self, row: usize) -> usize {
        if self.level().kind == ViewKind::Details {
            self.listing.disp_of(row)
        } else {
            self.row_line.get(row).copied().unwrap_or(0)
        }
    }

    pub(super) fn ensure_grid_lines(&mut self) {
        let level = self.level();
        if level.kind == ViewKind::Details || self.in_timeline() {
            return;
        }
        let width = f32::from(self.scroll.0.borrow().base_handle.bounds().size.width);
        let width = if width > 0. { width } else { 800. };
        let cell = level.cell_w + crate::ui::sf(4.);
        self.build_lines(((width - crate::ui::sf(8. + LIST_SCROLL_W)) / cell).floor().max(1.) as usize);
    }
}

/// True for macOS application bundle paths (`*.app`, case-insensitive).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn is_app_bundle(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))
}

/// Simulates symmetric middle truncation (`head…tail`) at `budget` Unicode chars.
fn symmetric_middle_preview_chars(chars: &[char], budget: usize) -> String {
    if chars.len() <= budget || budget < 6 {
        return chars.iter().collect();
    }
    let keep = budget - 1;
    let head = keep / 2;
    let tail = keep - head;
    let mut out = String::with_capacity(budget * 4);
    for &c in &chars[..head] {
        out.push(c);
    }
    out.push('…');
    for &c in &chars[chars.len() - tail..] {
        out.push(c);
    }
    out
}

fn format_disambiguated_middle(name: &str, chars: &[char], diff_at: usize, budget: usize) -> Option<String> {
    // Preserve extension/tail (up to 6 chars, e.g. ".txt" or ".docx") plus a short
    // leading prefix and a window centered on `diff_at`.
    let ext_len = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.chars().count() + 1)
        .filter(|&n| n >= 2 && n <= 7 && n < chars.len() / 2)
        .unwrap_or(4.min(chars.len() / 4));
    let head_len = (budget / 4).clamp(4, 12);
    let mid_budget = budget.saturating_sub(head_len + ext_len + 2).max(4);
    let mid_start = diff_at.saturating_sub(mid_budget / 3).max(head_len);
    let mid_end = (mid_start + mid_budget).min(chars.len().saturating_sub(ext_len));
    if mid_end <= mid_start {
        return None;
    }
    let mut out = String::with_capacity(name.len());
    for &c in &chars[..head_len] {
        out.push(c);
    }
    out.push('…');
    for &c in &chars[mid_start..mid_end] {
        out.push(c);
    }
    out.push('…');
    for &c in &chars[chars.len() - ext_len..] {
        out.push(c);
    }
    Some(out)
}

/// Precomputes middle-disambiguated labels for a visible slice in a single pass
/// using collision buckets, avoiding O(V²·len) repeated previews per frame.
pub(super) fn disambiguate_middle_slice(visible: &[&str], budget: usize) -> Vec<Option<String>> {
    let mut out = vec![None; visible.len()];
    if budget < 12 || visible.len() < 2 {
        return out;
    }
    let mut long_chars: Vec<Option<Vec<char>>> = vec![None; visible.len()];
    let mut buckets: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, &name) in visible.iter().enumerate() {
        // UTF-8 byte length is an upper bound on Unicode char count: skip short names in O(1).
        if name.len() <= budget {
            continue;
        }
        let chars: Vec<char> = name.chars().collect();
        if chars.len() <= budget {
            continue;
        }
        let preview = symmetric_middle_preview_chars(&chars, budget);
        long_chars[idx] = Some(chars);
        buckets.entry(preview).or_default().push(idx);
    }
    for indices in buckets.into_values() {
        if indices.len() < 2 {
            continue;
        }
        for &i in &indices {
            let name = visible[i];
            let Some(chars) = long_chars[i].as_deref() else { continue };
            let mut first_diff: Option<usize> = None;
            for &j in &indices {
                if visible[j] == name {
                    continue;
                }
                let Some(other_chars) = long_chars[j].as_deref() else { continue };
                let diff_at = chars
                    .iter()
                    .zip(other_chars.iter())
                    .position(|(a, b)| *a != *b)
                    .unwrap_or_else(|| chars.len().min(other_chars.len()));
                first_diff = Some(match first_diff {
                    Some(prev) => prev.min(diff_at),
                    None => diff_at,
                });
            }
            if let Some(diff_at) = first_diff {
                out[i] = format_disambiguated_middle(name, chars, diff_at, budget);
            }
        }
    }
    out
}

/// When two visible long filenames share the same symmetric middle-truncated
/// form (e.g. they differ right in the middle, like dates), returns a compact
/// Unicode-safe label that preserves the differing segment + extension.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn disambiguate_middle_name(name: &str, visible: &[&str], budget: usize) -> Option<String> {
    let idx = visible.iter().position(|&v| v == name)?;
    disambiguate_middle_slice(visible, budget).into_iter().nth(idx).flatten()
}

/// Small muted lock badge shown next to entries inside encrypted archives.
fn lock_badge(e: &Entry, color: Hsla) -> Option<AnyElement> {
    e.encrypted.then(|| {
        Icon::new(Lucide::Lock)
            .size_3()
            .flex_shrink_0()
            .text_color(color)
            .into_any_element()
    })
}

/// The name of an entry; symlinks get an arrow, optionally " → target", and
/// broken ones the error colour.
fn name_el(e: &Entry, show_target: bool, truncate_name: bool, cx: &App) -> Div {
    name_el_with(e, None, show_target, truncate_name, cx)
}

fn name_el_with(e: &Entry, display_override: Option<&str>, show_target: bool, truncate_name: bool, cx: &App) -> Div {
    let theme = cx.theme();
    let (muted, danger) = (theme.muted_foreground, theme.danger);
    let general = cx.try_global::<crate::settings::General>();
    let shown = e.shown(general.is_none_or(|g| g.show_extensions));
    let label_text = display_override.unwrap_or(shown.as_ref());
    let middle = display_override.is_none() && general.is_none_or(|g| g.cut_names_in_middle);
    // min_w_0 lets the name shrink inside the flex row, so it ends in an
    // ellipsis instead of being clipped on both sides when centred. In the
    // middle, two files that differ at the end stay told apart.
    let name = div()
        .when(truncate_name && middle, |d| d.min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis_middle())
        .when(truncate_name && !middle, |d| d.min_w_0().truncate())
        .child(label_text.to_string());
    if !e.link {
        return h_flex().min_w_0().overflow_hidden().child(name);
    }
    let name = name.when(e.broken, |d| d.text_color(danger));
    let target = e.target().filter(|_| show_target).map(|t| format!(" \u{2192} {}", t.display()));
    h_flex()
        .min_w_0()
        .overflow_hidden()
        .child(div().flex_shrink_0().text_color(if e.broken { danger } else { muted }).child("\u{21AA} "))
        .child(name)
        .when_some(target, |d, t| {
            d.child(div().min_w_0().truncate().text_color(if e.broken { danger } else { muted }).child(t))
        })
}
