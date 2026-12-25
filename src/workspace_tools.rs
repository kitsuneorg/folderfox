//! Unified search-mode selector and embedded heavy-tool host (Duplicates,
//! File Compare, Organizer) rendered inside the main workspace.
//!
//! This is a standalone crate module: all imports are explicit `crate::...`.

use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::ui::s;

// ---------------------------------------------------------------------------
// Unified search modes
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchMode {
    #[default]
    Auto,
    Name,
    Content,
    Tags,
    Semantic,
}

impl SearchMode {
    pub const ALL: [SearchMode; 5] = [
        SearchMode::Auto,
        SearchMode::Name,
        SearchMode::Content,
        SearchMode::Tags,
        SearchMode::Semantic,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SearchMode::Auto => tr("Авто"),
            SearchMode::Name => tr("Имя"),
            SearchMode::Content => tr("Содержимое"),
            SearchMode::Tags => tr("Теги"),
            SearchMode::Semantic => tr("Семантика"),
        }
    }
}

/// Case-insensitive (`Unicode`-safe) prefix strip that also tolerates leading
/// whitespace before the prefix.
fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let mut rest = s.trim_start();
    for pc in prefix.chars() {
        let rc = rest.chars().next()?;
        if !rc.to_lowercase().eq(pc.to_lowercase()) {
            return None;
        }
        rest = &rest[rc.len_utf8()..];
    }
    Some(rest)
}

fn strip_any_prefix<'a>(s: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    prefixes.iter().find_map(|p| strip_prefix_ci(s, p))
}

const CONTENT_PREFIXES: [&str; 2] = ["text:", "текст:"];
const TAG_PREFIXES: [&str; 2] = ["tag:", "тег:"];

/// Inspects leading prefixes and selects the corresponding search mode.
pub fn detect_search_mode(raw: &str) -> SearchMode {
    let trimmed = raw.trim_start();
    if strip_any_prefix(trimmed, &CONTENT_PREFIXES).is_some() {
        return SearchMode::Content;
    }
    for prefix in TAG_PREFIXES {
        for sign in ["", "-", "!"] {
            let candidate = format!("{sign}{prefix}");
            if strip_prefix_ci(trimmed, &candidate).is_some() {
                return SearchMode::Tags;
            }
        }
    }
    SearchMode::Auto
}

/// Removes a leading `text:`/`текст:`/`tag:`/`тег:` prefix (case-insensitive)
/// while preserving the query body.
pub fn strip_mode_prefix(raw: &str) -> &str {
    if let Some(rest) = strip_any_prefix(raw, &CONTENT_PREFIXES) {
        return rest.trim_start();
    }
    if let Some(rest) = strip_any_prefix(raw, &TAG_PREFIXES) {
        return rest.trim_start();
    }
    raw.trim()
}

fn has_tag_token(raw: &str) -> bool {
    raw.split_whitespace().any(|token| {
        let token = token.trim_start_matches(['-', '!']);
        TAG_PREFIXES.iter().any(|prefix| strip_prefix_ci(token, prefix).is_some())
    })
}

/// Rewrites `raw` so it matches the chosen search mode.
pub fn apply_search_mode(mode: SearchMode, raw: &str) -> String {
    match mode {
        SearchMode::Auto | SearchMode::Semantic => strip_mode_prefix(raw).trim().to_string(),
        SearchMode::Name => strip_mode_prefix(raw).trim().to_string(),
        SearchMode::Content => {
            if raw.trim().is_empty() {
                return String::new();
            }
            // Always normalize to `text:` (`content_search::parse_query` only
            // recognizes `text:`, not Russian `текст:`).
            let body = strip_mode_prefix(raw).trim();
            if body.is_empty() {
                return String::new();
            }
            format!("text:{body}")
        }
        SearchMode::Tags => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return String::new();
            }
            if has_tag_token(trimmed) {
                return trimmed.to_string();
            }
            let body = strip_mode_prefix(raw).trim();
            if body.is_empty() {
                return String::new();
            }
            format!("tag:{body}")
        }
    }
}

/// Placeholder text for the search input in the chosen mode.
pub fn placeholder_for_mode(mode: SearchMode, scope_hint: &str) -> String {
    match mode {
        SearchMode::Auto | SearchMode::Name => scope_hint.to_string(),
        SearchMode::Content => tr("Поиск по содержимому…").to_string(),
        SearchMode::Tags => tr("Фильтр по тегам (tag:важное)…").to_string(),
        SearchMode::Semantic => tr("Семантический поиск…").to_string(),
    }
}

/// Compact row of pill chips selecting the active [`SearchMode`].
pub fn render_mode_bar(
    current: SearchMode,
    has_semantic: bool,
    on_pick: impl Fn(SearchMode, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let on_pick: Rc<dyn Fn(SearchMode, &mut Window, &mut App)> = Rc::new(on_pick);
    let mut bar = h_flex().gap_1().items_center();
    for (ix, mode) in SearchMode::ALL.into_iter().enumerate() {
        if mode == SearchMode::Semantic && !has_semantic {
            continue;
        }
        let selected = mode == current;
        let pick = on_pick.clone();
        bar = bar.child(
            div()
                .id(("search-mode-chip", ix))
                .px_2()
                .py_0p5()
                .rounded_full()
                .border_1()
                .border_color(if selected { theme.primary } else { theme.border })
                .bg(if selected { theme.primary } else { theme.secondary })
                .text_color(if selected { theme.primary_foreground } else { theme.muted_foreground })
                .text_xs()
                .cursor_pointer()
                .child(mode.label())
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    window.prevent_default();
                    pick(mode, window, cx);
                }),
        );
    }
    bar.into_any_element()
}

// ---------------------------------------------------------------------------
// Embedded heavy tool host
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub enum EmbeddedTool {
    Dupes {
        dir: PathBuf,
        view: Entity<crate::dupes::DupesView>,
    },
    FileCompare {
        left: PathBuf,
        right: PathBuf,
        view: Entity<crate::file_compare_ui::CompareFilesModal>,
    },
    Organizer {
        dir: PathBuf,
        view: Entity<crate::organizer::OrganizerModal>,
    },
}

impl EmbeddedTool {
    pub fn title(&self) -> String {
        match self {
            EmbeddedTool::Dupes { .. } => tr("Поиск дубликатов").to_string(),
            EmbeddedTool::FileCompare { .. } => tr("Сравнение файлов").to_string(),
            EmbeddedTool::Organizer { .. } => tr("Автоорганизатор папки (правила)").to_string(),
        }
    }

    pub fn subtitle(&self) -> Option<SharedString> {
        match self {
            EmbeddedTool::Dupes { dir, .. } => Some(dir.display().to_string().into()),
            EmbeddedTool::FileCompare { left, right, .. } => {
                Some(crate::file_compare_ui::subtitle(left, right))
            }
            EmbeddedTool::Organizer { dir, .. } => Some(dir.display().to_string().into()),
        }
    }

    pub fn icon(&self) -> Lucide {
        match self {
            EmbeddedTool::Dupes { .. } => Lucide::Copy,
            EmbeddedTool::FileCompare { .. } => Lucide::FileDiff,
            EmbeddedTool::Organizer { .. } => Lucide::FolderSync,
        }
    }

    /// Releases resources owned by the active view (GPU images, diff state).
    pub fn cleanup(&self, cx: &mut App) {
        match self {
            EmbeddedTool::FileCompare { view, .. } => {
                let _ = view.update(cx, |v, cx| v.release_images(cx));
            }
            EmbeddedTool::Dupes { .. } | EmbeddedTool::Organizer { .. } => {}
        }
    }

    /// Renders the slim embedded header plus the active tool view.
    pub fn render_frame(
        &self,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, fg, primary) =
            (theme.muted_foreground, theme.border, theme.foreground, theme.primary);
        let title = self.title();
        let subtitle = self.subtitle();
        let icon = self.icon();
        let body: AnyElement = match self {
            EmbeddedTool::Dupes { view, .. } => view.clone().into_any_element(),
            EmbeddedTool::FileCompare { view, .. } => view.clone().into_any_element(),
            EmbeddedTool::Organizer { view, .. } => view.clone().into_any_element(),
        };

        v_flex()
            .size_full()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                h_flex()
                    .h(s(40.))
                    .flex_shrink_0()
                    .w_full()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        Button::new("embedded-tool-back")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::ArrowLeft)
                            .label(tr("Назад"))
                            .on_click(move |_, window, cx| on_close(window, cx)),
                    )
                    .child(Icon::new(icon).size_3p5().text_color(primary))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .truncate()
                            .child(title),
                    )
                    .when_some(subtitle, |row, sub| {
                        row.child(div().min_w_0().text_xs().text_color(muted).truncate().child(sub))
                    })
                    .child(div().flex_1())
                    .child(div().text_xs().text_color(muted).child("Esc")),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .p_3()
                    .child(body),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SearchMode, apply_search_mode, detect_search_mode, placeholder_for_mode, strip_mode_prefix,
        tr,
    };
    use core::prelude::v1::test;

    #[test]
    fn detect_mode_prefixes_ru_and_en() {
        assert_eq!(detect_search_mode("text:needle"), SearchMode::Content);
        assert_eq!(detect_search_mode("TEXT:needle"), SearchMode::Content);
        assert_eq!(detect_search_mode("  текст:игла"), SearchMode::Content);
        assert_eq!(detect_search_mode("tag:важное"), SearchMode::Tags);
        assert_eq!(detect_search_mode("тег:важное"), SearchMode::Tags);
        assert_eq!(detect_search_mode("-tag:skip"), SearchMode::Tags);
        assert_eq!(detect_search_mode("-тег:пропуск"), SearchMode::Tags);
        assert_eq!(detect_search_mode("!tag:skip"), SearchMode::Tags);
        assert_eq!(detect_search_mode("!тег:пропуск"), SearchMode::Tags);
        assert_eq!(detect_search_mode("plain query"), SearchMode::Auto);
        assert_eq!(detect_search_mode(""), SearchMode::Auto);
        assert_eq!(detect_search_mode("textual"), SearchMode::Auto);
    }

    #[test]
    fn strip_prefix_preserves_body() {
        assert_eq!(strip_mode_prefix("text:hello world"), "hello world");
        assert_eq!(strip_mode_prefix("ТЕКСТ:  игла"), "игла");
        assert_eq!(strip_mode_prefix("tag:важное"), "важное");
        assert_eq!(strip_mode_prefix("тег:важное"), "важное");
        assert_eq!(strip_mode_prefix("  plain  "), "plain");
        assert_eq!(strip_mode_prefix("text:"), "");
        assert_eq!(strip_mode_prefix(""), "");
    }

    #[test]
    fn apply_mode_transitions_and_empty_input() {
        // Auto strips any mode prefix.
        assert_eq!(apply_search_mode(SearchMode::Auto, "text:abc"), "abc");
        assert_eq!(apply_search_mode(SearchMode::Auto, "  tag:abc  "), "abc");
        assert_eq!(apply_search_mode(SearchMode::Name, "abc"), "abc");

        // Content adds a text: prefix (including normalizing Russian `текст:`) and is idempotent.
        assert_eq!(apply_search_mode(SearchMode::Content, "abc"), "text:abc");
        assert_eq!(apply_search_mode(SearchMode::Content, "текст:игла"), "text:игла");
        assert_eq!(apply_search_mode(SearchMode::Content, "tag:abc"), "text:abc");
        assert_eq!(
            apply_search_mode(SearchMode::Content, &apply_search_mode(SearchMode::Content, "abc")),
            "text:abc"
        );
        assert_eq!(apply_search_mode(SearchMode::Content, "text:text:abc"), "text:text:abc");
        assert_eq!(apply_search_mode(SearchMode::Content, "   "), "");
        assert_eq!(apply_search_mode(SearchMode::Content, "text:"), "");
        assert_eq!(apply_search_mode(SearchMode::Content, "текст:"), "");

        // Tags adds tag: and keeps existing tag tokens.
        assert_eq!(apply_search_mode(SearchMode::Tags, "важное"), "tag:важное");
        assert_eq!(apply_search_mode(SearchMode::Tags, "text:abc"), "tag:abc");
        assert_eq!(apply_search_mode(SearchMode::Tags, "-tag:skip foo"), "-tag:skip foo");
        assert_eq!(
            apply_search_mode(SearchMode::Tags, &apply_search_mode(SearchMode::Tags, "важное")),
            "tag:важное"
        );
        assert_eq!(apply_search_mode(SearchMode::Tags, "foo tag:bar"), "foo tag:bar");
        assert_eq!(apply_search_mode(SearchMode::Tags, ""), "");

        // Semantic behaves like a plain query.
        assert_eq!(apply_search_mode(SearchMode::Semantic, "text:кот"), "кот");

        // Switching Content -> Tags -> Name -> Auto.
        let q = apply_search_mode(SearchMode::Content, "needle");
        let q = apply_search_mode(SearchMode::Tags, &q);
        assert_eq!(q, "tag:needle");
        let q = apply_search_mode(SearchMode::Name, &q);
        assert_eq!(q, "needle");
        let q = apply_search_mode(SearchMode::Auto, &q);
        assert_eq!(q, "needle");
        assert_eq!(detect_search_mode(&q), SearchMode::Auto);
    }

    #[test]
    fn placeholders_cover_every_mode() {
        let scope = "Поиск в папке";
        assert_eq!(placeholder_for_mode(SearchMode::Auto, scope), scope);
        assert_eq!(placeholder_for_mode(SearchMode::Name, scope), scope);
        assert_eq!(placeholder_for_mode(SearchMode::Content, scope), tr("Поиск по содержимому…"));
        assert_eq!(
            placeholder_for_mode(SearchMode::Tags, scope),
            tr("Фильтр по тегам (tag:важное)…")
        );
        assert_eq!(placeholder_for_mode(SearchMode::Semantic, scope), tr("Семантический поиск…"));
        for mode in SearchMode::ALL {
            assert!(!placeholder_for_mode(mode, scope).is_empty());
        }
    }

    #[test]
    fn labels_cover_every_mode() {
        assert_eq!(SearchMode::ALL.len(), 5);
        assert_eq!(SearchMode::Auto.label(), tr("Авто"));
        assert_eq!(SearchMode::Name.label(), tr("Имя"));
        assert_eq!(SearchMode::Content.label(), tr("Содержимое"));
        assert_eq!(SearchMode::Tags.label(), tr("Теги"));
        assert_eq!(SearchMode::Semantic.label(), tr("Семантика"));
    }
}
