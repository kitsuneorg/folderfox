//! Dedicated GPUI view for the Workspace status bar.
//!
//! Keeping the status bar in its own `Entity` allows `PaneEvent::SelectionChanged`
//! (arrow-key cursor movement, selection changes) to redraw only `StatusBarView`
//! and `Preview` without re-rendering the entire `Workspace` (title bar, tabs,
//! toolbar, sidebar, split tree).

use std::rc::Rc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{OpenGitPanel, OpenSettings, OpenShelf, Workspace};
use crate::fs;
use crate::i18n::{tr, trf};
use crate::keymap;
use crate::ui::ButtonA11y as _;

pub(super) struct StatusBarView {
    ws: WeakEntity<Workspace>,
    _subs: Vec<Subscription>,
}

impl StatusBarView {
    pub(super) fn new(ws: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        let weak = ws.downgrade();
        let signals = crate::signals::entity(cx);
        let subs = vec![
            cx.observe(&ws, |_, _, cx| cx.notify()),
            cx.observe(&signals, |_, _, cx| cx.notify()),
        ];
        Self { ws: weak, _subs: subs }
    }
}

impl Render for StatusBarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(ws_entity) = self.ws.upgrade() else {
            return div().into_any_element();
        };
        let ws = ws_entity.read(cx);
        let ui = crate::settings::General::get(cx).ui;
        let show_perf = crate::settings::General::get(cx).show_perf;
        let shelf_n = crate::shelf::count(cx);

        let pane = ws.pane().clone();
        let summary = {
            let _p = crate::perf::part("ws:summary");
            let mut text = pane.read(cx).summary(cx);
            if let Some(tab) = ws.tabs.get(ws.active)
                && let Some(other) = tab.inactive()
                && tab.active().read(cx).selection_count() > 0
            {
                let key = keymap::shortcut("CopyOrRefresh", cx);
                let other_pane = other.read(cx);
                let src_has_rows = tab.active().read(cx).caps().has(crate::location::LocationCaps::ROWS);
                if !key.is_empty()
                    && src_has_rows
                    && crate::location::can_receive_transfer(other_pane.location())
                {
                    text = format!(
                        "{text} · {}",
                        trf("{} — копировать в «{}»", &[&key, &fs::display_name(&other_pane.path)])
                    );
                }
            }
            text
        };

        let git_branch = (ui.show_status_git && ui.feat_git)
            .then(|| pane.read(cx).git_branch())
            .flatten();
        let grid = pane.read(cx).is_grid();
        let zoom = pane.read(cx).zoom();

        let theme = cx.theme();
        let (border, muted, hover, warning) =
            (theme.border, theme.muted_foreground, theme.list_hover, theme.warning);
        let status_bg = crate::glass::status(cx);

        let ws_settings = self.ws.clone();
        let ws_shelf = self.ws.clone();
        let ws_git = self.ws.clone();
        let ws_list = self.ws.clone();
        let ws_grid = self.ws.clone();
        let ws_slider = self.ws.clone();
        let ws_reset = self.ws.clone();
        let downloads = Workspace::render_downloads_chip(self.ws.clone(), cx);

        h_flex()
            .px_2()
            .py_1()
            .bg(status_bg)
            .border_t_1()
            .border_color(border)
            .text_xs()
            .text_color(muted)
            .items_center()
            .gap_2()
            .child(
                Button::new("settings")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Settings)
                    .named_tooltip(trf("Настройки  {}", &[&keymap::shortcut("OpenSettings", cx)]))
                    .on_click(move |_, window, cx| {
                        let _ = ws_settings.update(cx, |this, cx| this.on_open_settings(&OpenSettings, window, cx));
                    }),
            )
            .child(div().flex_1().min_w_0().truncate().child(summary))
            .when(ui.feat_shelf && shelf_n > 0, |d| {
                d.child(
                    Button::new("status-shelf-chip")
                        .ghost()
                        .xsmall()
                        .icon(Lucide::Layers)
                        .label(trf("Полка: {}", &[&shelf_n]))
                        .on_click(move |_, window, cx| {
                            let _ = ws_shelf.update(cx, |this, cx| this.on_open_shelf(&OpenShelf, window, cx));
                        }),
                )
            })
            .children(downloads)
            .children(crate::updater_ui::badge())
            .when_some(git_branch, |d, branch| {
                d.child(
                    h_flex()
                        .id("status-git-branch")
                        .flex_shrink_0()
                        .gap_1()
                        .items_center()
                        .px_2()
                        .py(px(1.))
                        .rounded_md()
                        .border_1()
                        .border_color(border)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .child(Icon::new(Lucide::GitBranch).size_3().text_color(warning))
                        .child(branch)
                        .on_click(move |_, window, cx| {
                            let _ = ws_git.update(cx, |this, cx| this.on_open_git(&OpenGitPanel, window, cx));
                        }),
                )
            })
            .when(show_perf, |d| d.child(div().flex_shrink_0().child(crate::perf::badge())))
            .when(!ui.command_bar, |d| {
                let max = crate::pane::ZOOM_MAX;
                d.child(
                    h_flex()
                        .gap_0p5()
                        .child(
                            Button::new("st-view-list")
                                .ghost()
                                .xsmall()
                                .icon(Lucide::List)
                                .selected(!grid)
                                .named_tooltip(tr("Таблица"))
                                .on_click(move |_, _, cx| {
                                    let _ = ws_list.update(cx, |this, cx| {
                                        this.pane().clone().update(cx, |p, cx| p.show_table(cx));
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Button::new("st-view-grid")
                                .ghost()
                                .xsmall()
                                .icon(Lucide::LayoutGrid)
                                .selected(grid)
                                .named_tooltip(tr("Плитка"))
                                .on_click(move |_, _, cx| {
                                    let _ = ws_grid.update(cx, |this, cx| {
                                        this.pane().clone().update(cx, |p, cx| p.show_grid(cx));
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .child(crate::ui::slider(
                    "zoom-slider",
                    zoom / max,
                    crate::ui::s(140.),
                    Rc::new(move |frac, _, cx| {
                        let level = crate::pane::snap_zoom(frac * max);
                        let _ = ws_slider.update(cx, |this, cx| {
                            this.pane().clone().update(cx, |p, cx| p.set_zoom(level, cx));
                            cx.notify();
                        });
                    }),
                    None,
                    cx,
                ))
                .child(
                    Button::new("files-zoom")
                        .ghost()
                        .xsmall()
                        .label(trf("{} пикс.", &[&crate::pane::zoom_px(zoom)]))
                        .tooltip(tr(
                            "Размер значков: Ctrl+колесо мыши, клик — обычный. Масштаб интерфейса — Ctrl+= / Ctrl+-",
                        ))
                        .on_click(move |_, _, cx| {
                            let _ = ws_reset.update(cx, |this, cx| {
                                this.pane().clone().update(cx, |p, cx| p.set_zoom(crate::pane::DEFAULT_ZOOM, cx));
                                cx.notify();
                            });
                        }),
                )
            })
            .into_any_element()
    }
}
