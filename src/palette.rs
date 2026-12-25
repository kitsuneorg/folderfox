//! Command palette (Ctrl+Shift+P): every command of `keymap::actions()` with
//! its label, group and keys, filtered by what is typed. Enter or a click runs
//! the command in the active pane; the last ten used come first.

use crate::ui::CenteredDialog as _;
use std::sync::Mutex;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::keymap;
use crate::workspace::Workspace;

const RECENT_MAX: usize = 10;
const SHOWN_MAX: usize = 60;

/// Ids of the commands run last, newest first.
static RECENT: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn remember(id: &str) {
    if let Ok(mut r) = RECENT.lock() {
        r.retain(|x| *x != id);
        r.insert(0, id.to_string());
        r.truncate(RECENT_MAX);
    }
}

fn recent() -> Vec<String> {
    RECENT.lock().map(|r| r.clone()).unwrap_or_default()
}

struct Item {
    id: String,
    label: SharedString,
    group: &'static str,
    keys: String,
    /// Lowercased "label russian-label id group" searched by the query.
    haystack: Vec<char>,
    /// Short translated reason when the command is unavailable in the current context.
    disabled_reason: Option<SharedString>,
    /// An action of a plugin instead of a command.
    plugin: Option<crate::plugins_ui::Offered>,
}

/// Subsequence match of `q` (lowercased) in `text`; consecutive characters
/// and a match at the start of a word score more. None when not all found.
fn score(q: &[char], text: &[char]) -> Option<i64> {
    let (mut qi, mut s, mut last) = (0, 0i64, None::<usize>);
    for (i, c) in text.iter().enumerate() {
        if qi < q.len() && *c == q[qi] {
            s += if last == Some(i.wrapping_sub(1)) { 8 } else { 1 };
            if i == 0 || text[i - 1] == ' ' {
                s += 6;
            }
            last = Some(i);
            qi += 1;
        }
    }
    (qi == q.len()).then_some(s)
}

/// Indices of `items` matching `query`, best first; with no query the
/// recently used first, then the registry order.
fn filter(items: &[Item], query: &str, recent: &[String]) -> Vec<usize> {
    let q: Vec<char> = query.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    let recency = |id: &str| recent.iter().position(|r| *r == id).map_or(0, |p| (RECENT_MAX - p) as i64);
    let mut scored: Vec<(i64, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            let base = if q.is_empty() { 0 } else { score(&q, &it.haystack)? * 10 };
            // A whole-substring hit beats a scattered one.
            let bonus = if !q.is_empty() && it.haystack.windows(q.len()).any(|w| w == &q[..]) { 200 } else { 0 };
            // Enabled commands rank above unavailable ones so valid actions stay first.
            let avail_penalty = if it.disabled_reason.is_some() { -50_000 } else { 0 };
            Some((base + bonus + recency(&it.id) * 1000 + avail_penalty - i as i64 / 4, i))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().take(SHOWN_MAX).map(|(_, i)| i).collect()
}

fn items(cmd_ctx: Option<&crate::commands::CommandCtx>, cx: &App) -> Vec<Item> {
    let defs = keymap::actions();
    let general = crate::settings::General::get(cx);
    let plugins = crate::plugins_ui::actions(&general, folderfox_plugin::Place::Background, &[]);
    let plugins = plugins.into_iter().map(|a| Item {
        id: a.row(),
        label: a.label.clone(),
        group: "Плагины",
        keys: String::new(),
        haystack: format!("{} {}", a.label, a.row()).to_lowercase().chars().collect(),
        disabled_reason: None,
        plugin: Some(a),
    });
    keymap::rows(cx)
        .into_iter()
        .filter_map(|(id, label, group, keys, _)| {
            let av = match cmd_ctx {
                Some(ctx) => crate::commands::availability(id, ctx),
                None if id == "OpenPalette" => crate::commands::Availability::Hidden,
                None => crate::commands::Availability::Enabled,
            };
            if av.is_hidden() {
                return None;
            }
            let disabled_reason = av.disabled_reason().map(|r| tr(r).into());
            let ru = defs.iter().find(|d| d.id == id).map(|d| d.label).unwrap_or(label);
            // Both the shown and the Russian label are searchable.
            let haystack = format!("{label} {ru} {id} {}", tr(group)).to_lowercase().chars().collect();
            Some(Item {
                id: id.to_string(),
                label: label.into(),
                group,
                keys: keys.iter().map(|k| keymap::display(k)).collect::<Vec<_>>().join(" / "),
                haystack,
                disabled_reason,
                plugin: None,
            })
        })
        .chain(plugins)
        .collect()
}

/// Opens the palette as a dialog over `workspace`.
///
/// `cmd_ctx` MUST be computed by the caller before opening when invoked from
/// inside a `Workspace` update handler to avoid re-entrantly reading `workspace`.
pub fn open(
    workspace: WeakEntity<Workspace>,
    cmd_ctx: Option<crate::commands::CommandCtx>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| Palette::new(items(cmd_ctx.as_ref(), cx), workspace, window, cx));
    let input = view.read(cx).input.clone();
    let first = std::cell::Cell::new(true);
    window.open_centered(cx, move |dialog, window, cx| {
        if first.replace(false) {
            input.focus_handle(cx).focus(window, cx);
        }
        dialog.title(tr("Палитра команд")).w(crate::ui::s(640.)).child(view.clone())
    });
}

pub struct Palette {
    input: Entity<InputState>,
    items: Vec<Item>,
    selected: usize,
    /// Scroll of the result list, kept on the selected row.
    scroll: ScrollHandle,
    workspace: WeakEntity<Workspace>,
    _subs: Vec<Subscription>,
}

impl Palette {
    fn new(items: Vec<Item>, workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Команда или путь (C:\\..., /...)")));
        let subs = vec![cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.selected = 0;
                this.scroll.scroll_to_item(0);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.run_selected(window, cx),
            _ => {}
        })];
        Self { input, items, selected: 0, scroll: ScrollHandle::new(), workspace, _subs: subs }
    }

    fn matches(&self, cx: &App) -> Vec<usize> {
        filter(&self.items, self.input.read(cx).value().as_ref(), &recent())
    }

    fn looks_like_path(q: &str) -> bool {
        let t = q.trim();
        t.starts_with('/')
            || t.starts_with("\\\\")
            || (t.len() >= 3
                && t.as_bytes()[0].is_ascii_alphabetic()
                && t.as_bytes()[1] == b':'
                && matches!(t.as_bytes()[2], b'\\' | b'/'))
    }

    fn run_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.input.read(cx).value().trim().to_string();
        if Self::looks_like_path(&raw) && self.matches(cx).is_empty() {
            window.close_dialog(cx);
            crate::workspace::api_open(std::path::PathBuf::from(raw), false, None, cx);
            return;
        }
        let Some(&ix) = self.matches(cx).get(self.selected) else { return };
        self.run(ix, window, cx);
    }

    fn run(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.items[ix].disabled_reason.clone() {
            window.push_notification(reason, cx);
            return;
        }
        let id = self.items[ix].id.clone();
        remember(&id);
        window.close_dialog(cx);
        // Pane commands act where the focus is: give it to the active pane.
        let _ = self.workspace.update(cx, |ws, cx| ws.focus_active(window, cx));
        if let Some(offered) = self.items[ix].plugin.clone() {
            let dir = self.workspace.update(cx, |ws, cx| ws.active_pane().read(cx).local_folder()).ok().flatten();
            crate::plugins_ui::run(offered, dir, Vec::new(), window, cx);
            return;
        }
        if let Some(def) = keymap::actions().into_iter().find(|d| d.id == id) {
            window.dispatch_action((def.make)(), cx);
        }
    }
}

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let raw_query = self.input.read(cx).value().trim().to_string();
        let path_jump = Self::looks_like_path(&raw_query).then_some(raw_query);
        // Only the list scrolls: snap height to an exact multiple of row height
        // so partial clipped rows never peek at the bottom edge on compact windows.
        const PALETTE_ROW_H: f32 = 28.;
        let chrome = 270. + if path_jump.is_some() { 36. } else { 0. };
        let raw_h = (f32::from(window.viewport_size().height) / crate::ui::scale() - chrome).clamp(PALETTE_ROW_H * 3., 380.);
        let list_h = ((raw_h / PALETTE_ROW_H).floor() * PALETTE_ROW_H).max(PALETTE_ROW_H * 3.);
        let matches = self.matches(cx);
        self.selected = self.selected.min(matches.len().saturating_sub(1));
        let theme = cx.theme();
        let (active, hover, muted) = (theme.list_active, theme.list_hover, theme.muted_foreground);
        let count = matches.len();
        let path_is_primary = path_jump.is_some() && count == 0;
        v_flex()
            .gap_2()
            .capture_key_down(cx.listener(move |this, ev: &KeyDownEvent, _, cx| match ev.keystroke.key.as_str() {
                "down" => {
                    this.selected = (this.selected + 1).min(count.saturating_sub(1));
                    this.scroll.scroll_to_item(this.selected);
                    cx.stop_propagation();
                    cx.notify();
                }
                "up" => {
                    this.selected = this.selected.saturating_sub(1);
                    this.scroll.scroll_to_item(this.selected);
                    cx.stop_propagation();
                    cx.notify();
                }
                _ => {}
            }))
            .child(Input::new(&self.input))
            .when_some(path_jump, |d, target| {
                let go = target.clone();
                d.child(
                    h_flex()
                        .id("palette-path-jump")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .when(path_is_primary, |r| r.bg(active))
                        .when(!path_is_primary, |r| r.hover(move |s| s.bg(hover)))
                        .cursor_pointer()
                        .child(div().text_sm().child(trf("Перейти к пути: {}", &[&target])))
                        .on_click(cx.listener(move |_, _, window, cx| {
                            window.close_dialog(cx);
                            crate::workspace::api_open(std::path::PathBuf::from(&go), false, None, cx);
                        })),
                )
            })
            .child(
                v_flex()
                    .id("palette-list")
                    .role(Role::List)
                    .max_h(crate::ui::s(list_h))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .when(count == 0 && !path_is_primary, |list| {
                        list.child(
                            div()
                                .px_2()
                                .py_4()
                                .text_xs()
                                .text_color(muted)
                                .child(tr("Ничего не найдено")),
                        )
                    })
                    .children(matches.into_iter().enumerate().map(|(row, ix)| {
                        let it = &self.items[ix];
                        let is_sel = row == self.selected;
                        let disabled = it.disabled_reason.is_some();
                        let reason = it.disabled_reason.clone();
                        h_flex()
                            .id(("palette-row", row))
                            .role(Role::ListItem)
                            .aria_label(it.label.clone())
                            .aria_selected(is_sel)
                            .when(is_sel, |d| d.aria_active_descendant())
                            .h(crate::ui::s(PALETTE_ROW_H))
                            .items_center()
                            .px_2()
                            .gap_3()
                            .rounded_md()
                            .when(!disabled, |d| d.cursor_pointer())
                            .when(disabled, |d| d.opacity(0.55))
                            .when(is_sel, |d| d.bg(active))
                            .when(!is_sel && !disabled, |d| d.hover(move |s| s.bg(hover)))
                            .child(
                                div()
                                    .text_sm()
                                    .flex_shrink_0()
                                    .when(disabled, |d| d.text_color(muted))
                                    .child(it.label.clone()),
                            )
                            .child(div().text_xs().text_color(muted).truncate().child(tr(it.group)))
                            .child(div().flex_1())
                            .when_some(reason, |d, r| {
                                d.child(div().text_xs().text_color(muted).flex_shrink_0().child(r))
                            })
                            .when(!disabled && !it.keys.is_empty(), |d| {
                                d.child(crate::ui::kbd(it.keys.clone(), cx))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| this.run(ix, window, cx)))
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Item, filter};

    fn item(id: &'static str, label: &'static str) -> Item {
        let haystack = format!("{label} {id}").to_lowercase().chars().collect();
        Item { id: id.into(), label: label.into(), group: "", keys: String::new(), haystack, disabled_reason: None, plugin: None }
    }

    #[test]
    fn filters_and_ranks() {
        let items = vec![item("Refresh", "Обновить"), item("Rename", "Переименовать"), item("NewTab", "Новая вкладка")];
        assert_eq!(filter(&items, "", &[]).len(), 3);
        assert_eq!(filter(&items, "nwtb", &[]), vec![2]);
        assert_eq!(filter(&items, "обнов", &[]), vec![0]);
        assert!(filter(&items, "zzz", &[]).is_empty());
        // Recently used first with an empty query.
        assert_eq!(filter(&items, "", &["NewTab".to_string()])[0], 2);
    }
}
