//! DigUp-style Semantic Search dialog: search bar + modality filter chips on top,
//! ranked results on the left, live file preview + matched location/excerpt on the right.

use std::path::{Path, PathBuf};
use std::time::Duration;

use folderfox_plugin::SearchHit;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::fs;
use crate::i18n::{tr, trf};
use crate::preview::Preview;
use crate::ui::{CenteredDialog as _, ResizableSpec};
use crate::workspace::Workspace;

#[derive(Clone, Copy, PartialEq, Eq)]
enum KindFilter {
    All,
    Text,
    Code,
    Doc,
    Image,
    Media,
}

impl KindFilter {
    const ALL: [Self; 6] = [Self::All, Self::Text, Self::Code, Self::Doc, Self::Image, Self::Media];

    fn label(self) -> &'static str {
        match self {
            Self::All => "Все",
            Self::Text => "Текст",
            Self::Code => "Код",
            Self::Doc => "Документы",
            Self::Image => "Фото",
            Self::Media => "Медиа",
        }
    }

    fn matches(self, kind: &str) -> bool {
        match self {
            Self::All => true,
            Self::Text => kind == "text",
            Self::Code => kind == "code",
            Self::Doc => matches!(kind, "doc" | "pdf"),
            Self::Image => kind == "image",
            Self::Media => matches!(kind, "video" | "audio"),
        }
    }
}

pub fn open(root: PathBuf, workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    open_with_query(root, None, workspace, window, cx);
}

pub fn open_with_query(
    root: PathBuf,
    initial_query: Option<String>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    if crate::plugins::search_plugin_id().is_none() {
        window.push_notification(
            tr("Установите и включите плагин «Умный поиск» в Настройки → Плагины"),
            cx,
        );
        return;
    }
    let view = cx.new(|cx| SemanticSearchView::new(root, initial_query, workspace, window, cx));
    let input = view.read(cx).input.clone();
    let first = std::cell::Cell::new(true);
    window.open_resizable_centered(cx, ResizableSpec::design(980., 680., 600., 380.), move |dialog, window, cx| {
        if first.replace(false) {
            input.update(cx, |st, cx| st.focus(window, cx));
        }
        dialog
            .title(tr("Умный поиск"))
            .on_ok(|_, _, _| false)
            .child(view.clone())
    });
}

pub struct SemanticSearchView {
    input: Entity<InputState>,
    root: PathBuf,
    scope_here: bool,
    filter: KindFilter,
    loading: bool,
    error: String,
    hits: Vec<SearchHit>,
    selected: usize,
    scroll: ScrollHandle,
    preview: Entity<Preview>,
    previewed_path: Option<PathBuf>,
    _search_task: Option<Task<()>>,
    _preview_task: Option<Task<()>>,
    workspace: WeakEntity<Workspace>,
    _subs: Vec<Subscription>,
}

impl SemanticSearchView {
    fn new(
        root: PathBuf,
        initial_query: Option<String>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial = initial_query.map(|q| q.trim().to_string()).filter(|q| !q.is_empty());
        let input = cx.new(|cx| {
            let s = InputState::new(window, cx).placeholder(tr("Опишите файл, сцену, документ или смысл…"));
            match &initial {
                Some(q) => s.default_value(q.clone()),
                None => s,
            }
        });
        let preview = cx.new(Preview::new);
        let subs = vec![cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.selected = 0;
                this.scroll.scroll_to_item(0);
                this.schedule_search(cx);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                let m = window.modifiers();
                if m.control {
                    this.reveal_selected(true, window, cx);
                } else if m.alt {
                    this.reveal_selected(false, window, cx);
                } else {
                    this.open_selected_file(window, cx);
                }
            }
            _ => {}
        })];
        let mut view = Self {
            input,
            root,
            scope_here: false,
            filter: KindFilter::All,
            loading: false,
            error: String::new(),
            hits: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            preview,
            previewed_path: None,
            _search_task: None,
            _preview_task: None,
            workspace,
            _subs: subs,
        };
        if initial.is_some() {
            view.schedule_search(cx);
        }
        view
    }

    fn visible_hits(&self) -> Vec<SearchHit> {
        self.hits
            .iter()
            .filter(|h| self.filter.matches(&h.kind))
            .cloned()
            .collect()
    }

    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().trim().to_string();
        if query.chars().count() < 2 {
            self._search_task = None;
            self.hits.clear();
            self.loading = false;
            self.error.clear();
            self.sync_preview(cx);
            return;
        }
        self.loading = true;
        self.error.clear();
        let root = self.scope_here.then(|| self.root.clone()).filter(|p| p.is_dir());
        self._search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            let rx = match crate::plugins::search_async(&query, root, 40, Duration::from_secs(20)) {
                Ok(rx) => rx,
                Err(err) => {
                    let _ = this.update(cx, |this, cx| {
                        this.loading = false;
                        this.hits.clear();
                        this.error = err;
                        this.sync_preview(cx);
                        cx.notify();
                    });
                    return;
                }
            };
            if let Ok(res) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    this.loading = false;
                    match res {
                        Ok(hits) => {
                            this.hits = hits;
                            this.error.clear();
                            this.selected = 0;
                        }
                        Err(err) => {
                            this.hits.clear();
                            this.error = err;
                        }
                    }
                    this.sync_preview(cx);
                    cx.notify();
                });
            }
        }));
    }

    fn sync_preview(&mut self, cx: &mut Context<Self>) {
        let visible = self.visible_hits();
        let wanted = visible.get(self.selected).map(|h| h.path.clone());
        if wanted == self.previewed_path {
            return;
        }
        self.previewed_path = wanted.clone();
        let Some(path) = wanted else {
            self._preview_task = None;
            self.preview.update(cx, |p, cx| p.show(None, cx));
            return;
        };
        self._preview_task = Some(cx.spawn(async move |this, cx| {
            let p_bg = path.clone();
            let entry = cx.background_spawn(async move { fs::entry_of(&p_bg) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.previewed_path.as_ref() != Some(&path) {
                    return;
                }
                let item = entry.map(|e| (path, e));
                this.preview.update(cx, |p, cx| p.show(item, cx));
                cx.notify();
            });
        }));
    }

    fn select_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        let count = self.visible_hits().len();
        self.selected = ix.min(count.saturating_sub(1));
        self.scroll.scroll_to_item(self.selected);
        self.sync_preview(cx);
        cx.notify();
    }

    fn open_selected_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.visible_hits();
        let Some(hit) = visible.get(self.selected).cloned() else { return };
        window.close_dialog(cx);
        crate::ops::open_reporting(hit.path, window, cx);
    }

    fn reveal_selected(&mut self, in_split: bool, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.visible_hits();
        let Some(hit) = visible.get(self.selected).cloned() else { return };
        window.close_dialog(cx);
        let parent = hit.path.parent().map(Path::to_path_buf).unwrap_or_else(|| hit.path.clone());
        let name = hit.path.file_name().map(|n| n.to_string_lossy().into_owned());
        let _ = self.workspace.update(cx, |ws, cx| {
            if in_split {
                ws.split_active_pane(folderfox_core::split_tree::SplitAxis::Horizontal, parent, false, window, cx);
            } else {
                ws.navigate(parent, window, cx);
            }
            if let Some(name) = name {
                ws.pane().update(cx, |p, _| p.select_name(name));
            }
        });
    }
}

fn kind_icon(kind: &str) -> Lucide {
    match kind {
        "code" => Lucide::Code,
        "text" | "doc" | "pdf" => Lucide::FileText,
        "image" | "video" => Lucide::Image,
        "audio" => Lucide::Music,
        _ => Lucide::File,
    }
}

impl Render for SemanticSearchView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self.visible_hits();
        let count = visible.len();
        if count > 0 && self.selected >= count {
            self.selected = count - 1;
        }
        let current = visible.get(self.selected).cloned();
        let theme = cx.theme();
        let (border, active, muted, primary, danger, panel_bg) = (
            theme.border,
            theme.list_active,
            theme.muted_foreground,
            theme.primary,
            theme.danger,
            theme.secondary,
        );
        let scope_here = self.scope_here;
        let active_filter = self.filter;

        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .capture_key_down(cx.listener(move |this, ev: &KeyDownEvent, _window, cx| {
                match ev.keystroke.key.as_str() {
                    "down" => {
                        this.select_index(this.selected + 1, cx);
                        cx.stop_propagation();
                    }
                    "up" => {
                        this.select_index(this.selected.saturating_sub(1), cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            // Search input + scope toggle
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.input)))
                    .child(
                        Button::new("sem-scope")
                            .xsmall()
                            .when(scope_here, |b| b.primary())
                            .when(!scope_here, |b| b.ghost())
                            .icon(Lucide::Folder)
                            .label(if scope_here { tr("Текущая папка") } else { tr("Везде") })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.scope_here = !this.scope_here;
                                this.schedule_search(cx);
                                cx.notify();
                            })),
                    ),
            )
            // Modality filter chips + result counter
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .children(KindFilter::ALL.into_iter().enumerate().map(|(ix, f)| {
                        let on = active_filter == f;
                        Button::new(("sem-filter", ix))
                            .xsmall()
                            .when(on, |b| b.primary())
                            .when(!on, |b| b.ghost())
                            .label(tr(f.label()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.filter = f;
                                this.selected = 0;
                                this.scroll.scroll_to_item(0);
                                this.sync_preview(cx);
                                cx.notify();
                            }))
                    }))
                    .child(div().flex_1())
                    .child(div().text_xs().text_color(muted).child(if self.loading {
                        tr("Поиск по смыслу…").to_string()
                    } else if count > 0 {
                        trf("Найдено: {}", &[&count])
                    } else {
                        String::new()
                    })),
            )
            // Two-column body: results list (left) + matched excerpt & live preview (right)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .border_t_1()
                    .border_color(border)
                    .pt_2()
                    // Left column: ranked hits
                    .child(
                        v_flex()
                            .id("sem-results-list")
                            .w(crate::ui::s(350.))
                            .h_full()
                            .flex_shrink_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .pr_1()
                            .gap_1()
                            .when(!self.error.is_empty(), |d| {
                                d.child(div().px_2().py_3().text_xs().text_color(danger).child(self.error.clone()))
                            })
                            .when(self.error.is_empty() && !self.loading && visible.is_empty(), |d| {
                                d.child(
                                    div()
                                        .px_2()
                                        .py_3()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(tr("Введите запрос (от 2 символов) для поиска по смыслу")),
                                )
                            })
                            .children(visible.iter().enumerate().map(|(i, hit)| {
                                let label = fs::display_name(&hit.path);
                                let parent = hit
                                    .path
                                    .parent()
                                    .map(|p| p.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                let pct = format!("{}%", (hit.score * 100.0).round() as u32);
                                let loc = hit.location.clone();
                                let snippet = hit.snippet.clone();
                                v_flex()
                                    .id(("sem-hit", i))
                                    .px_2()
                                    .py_1p5()
                                    .gap_0p5()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .when(i == self.selected, |d| d.bg(active))
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(Icon::new(kind_icon(&hit.kind)).size_3p5().text_color(primary))
                                            .child(div().text_sm().flex_1().min_w_0().truncate().child(label))
                                            .when(!loc.is_empty(), |d| {
                                                d.child(div().text_xs().text_color(muted).flex_shrink_0().child(loc))
                                            })
                                            .child(div().text_xs().text_color(primary).flex_shrink_0().child(pct)),
                                    )
                                    .when(!snippet.is_empty(), |d| {
                                        d.child(div().pl_5().text_xs().text_color(muted).truncate().child(snippet))
                                    })
                                    .child(div().pl_5().text_size(crate::ui::s(11.)).text_color(muted).truncate().child(parent))
                                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                        this.select_index(i, cx);
                                        if ev.click_count() >= 2 {
                                            this.open_selected_file(window, cx);
                                        }
                                    }))
                            })),
                    )
                    // Right column: matched context + live Preview
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .border_l_1()
                            .border_color(border)
                            .pl_3()
                            .gap_2()
                            .when_some(current, |col, hit| {
                                let full_path = hit.path.to_string_lossy().into_owned();
                                let has_match_info = !hit.location.is_empty() || !hit.snippet.is_empty();
                                col.child(
                                    v_flex()
                                        .gap_1p5()
                                        .child(
                                            h_flex()
                                                .gap_1()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_xs()
                                                        .text_color(muted)
                                                        .truncate()
                                                        .child(full_path),
                                                )
                                                .child(
                                                    Button::new("sem-open-file")
                                                        .xsmall()
                                                        .primary()
                                                        .label(tr("Открыть"))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.open_selected_file(window, cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new("sem-reveal")
                                                        .xsmall()
                                                        .ghost()
                                                        .label(tr("В папке"))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.reveal_selected(false, window, cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new("sem-split")
                                                        .xsmall()
                                                        .ghost()
                                                        .label(tr("В сплите"))
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.reveal_selected(true, window, cx);
                                                        })),
                                                ),
                                        )
                                        .when(has_match_info, |d| {
                                            d.child(
                                                v_flex()
                                                    .px_2p5()
                                                    .py_1p5()
                                                    .gap_0p5()
                                                    .rounded_md()
                                                    .bg(panel_bg)
                                                    .border_l_2()
                                                    .border_color(primary)
                                                    .child(
                                                        h_flex()
                                                            .gap_2()
                                                            .items_center()
                                                            .child(
                                                                div()
                                                                    .text_size(crate::ui::s(11.))
                                                                    .font_weight(FontWeight::SEMIBOLD)
                                                                    .text_color(primary)
                                                                    .child(tr("Совпадение")),
                                                            )
                                                            .when(!hit.location.is_empty(), |h| {
                                                                h.child(
                                                                    div()
                                                                        .text_size(crate::ui::s(11.))
                                                                        .text_color(muted)
                                                                        .child(hit.location.clone()),
                                                                )
                                                            }),
                                                    )
                                                    .when(!hit.snippet.is_empty(), |box_d| {
                                                        box_d.child(div().text_xs().child(hit.snippet.clone()))
                                                    }),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_h_0()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .child(self.preview.clone()),
                                )
                            }),
                    ),
            )
            // Bottom keyboard hints
            .child(
                div().text_xs().text_color(muted).child(tr(
                    "↑↓ — выбор · Enter — открыть · Alt+Enter — в папке · Ctrl+Enter — в сплите · Esc — закрыть",
                )),
            )
    }
}
