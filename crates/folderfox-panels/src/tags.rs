//! Colored file tags persisted in `<config>/FolderFox/tags.json`.

use crate::ui::CenteredDialog as _;
use std::path::{Path, PathBuf};

use folderfox_core::tags::{TagDef, TagError, TagStore};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;

/// Drag payload for dropping a tag from the sidebar onto files or folders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraggedTag(pub String);

/// Default palette of 6-digit RGB hex colors (without `#`) for tag pickers.
pub const TAG_PALETTE: &[&str] = &[
    "ef4444", "f97316", "eab308", "22c55e", "14b8a6", "06b6d4",
    "3b82f6", "6366f1", "a855f7", "ec4899", "64748b", "78716c",
];

pub struct TagsGlobal(pub TagStore);
impl Global for TagsGlobal {}

fn tags_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("tags.json"))
}

pub fn init(cx: &mut App) {
    let store: TagStore = tags_file()
        .map(|f| crate::util::load_json_resilient(&f))
        .unwrap_or_default();
    cx.set_global(TagsGlobal(store));
}

fn save(cx: &App) {
    if let Some(g) = cx.try_global::<TagsGlobal>()
        && let Some(path) = tags_file()
    {
        crate::util::write_json_later(&path, &g.0);
    }
}

use folderfox_core::tags::take_pending;
pub use folderfox_core::tags::queue_moves;

/// Applies one batch simultaneously: goes through temporary keys so swaps
/// (a<->b) do not merge tags. Returns true if anything changed.
pub fn remap_store(store: &mut TagStore, pairs: &[(PathBuf, PathBuf)]) -> bool {
    let tmp = |i: usize| pairs[i].0.with_file_name(format!(".folderfox-tagremap-{i}"));
    let mut changed = false;
    for (i, (from, _)) in pairs.iter().enumerate() {
        changed |= store.rename_path(from, &tmp(i));
    }
    for (i, (_, to)) in pairs.iter().enumerate() {
        changed |= store.rename_path(&tmp(i), to);
    }
    changed
}

/// Re-keys tags for the given moves right away and saves `tags.json` if needed.
pub fn remap(pairs: &[(PathBuf, PathBuf)], cx: &mut App) {
    if !cx.has_global::<TagsGlobal>() || pairs.is_empty() {
        return;
    }
    if cx.update_global::<TagsGlobal, bool>(|g, _| remap_store(&mut g.0, pairs)) {
        save(cx);
    }
}

/// Applies queued batches in order (cheap no-op when the queue is empty).
pub fn apply_pending(cx: &mut App) {
    let batches = take_pending();
    if batches.is_empty() || !cx.has_global::<TagsGlobal>() {
        return;
    }
    let changed = cx.update_global::<TagsGlobal, bool>(|g, _| {
        batches.iter().fold(false, |c, b| remap_store(&mut g.0, b) | c)
    });
    if changed {
        save(cx);
        cx.refresh_windows();
    }
}

/// The name as shown: the built-in tags are stored with Russian names, and
/// one the user has not renamed reads in the current language.
pub fn shown_name(def: &TagDef) -> String {
    match TagStore::default().defs.iter().any(|d| d.id == def.id && d.name == def.name) {
        true => crate::i18n::label(&def.name).to_string(),
        false => def.name.clone(),
    }
}

pub fn tags_of(path: &Path, cx: &App) -> Vec<TagDef> {
    cx.try_global::<TagsGlobal>()
        .map(|g| g.0.tags_of(path).into_iter().cloned().collect())
        .unwrap_or_default()
}

pub fn create_tag(name: &str, hex_color: &str, cx: &mut App) -> Result<TagDef, TagError> {
    if !cx.has_global::<TagsGlobal>() {
        return Err(TagError::NotFound);
    }
    let result = cx.update_global::<TagsGlobal, Result<TagDef, TagError>>(|g, _| {
        g.0.create_tag(name, hex_color)
    });
    if result.is_ok() {
        save(cx);
        cx.refresh_windows();
    }
    result
}

pub fn rename_tag(id: &str, new_name: &str, cx: &mut App) -> Result<(), TagError> {
    if !cx.has_global::<TagsGlobal>() {
        return Err(TagError::NotFound);
    }
    let result = cx.update_global::<TagsGlobal, Result<(), TagError>>(|g, _| {
        g.0.rename_tag(id, new_name)
    });
    if result.is_ok() {
        save(cx);
        cx.refresh_windows();
    }
    result
}

pub fn recolor_tag(id: &str, hex_color: &str, cx: &mut App) -> Result<(), TagError> {
    if !cx.has_global::<TagsGlobal>() {
        return Err(TagError::NotFound);
    }
    let result = cx.update_global::<TagsGlobal, Result<(), TagError>>(|g, _| {
        g.0.recolor_tag(id, hex_color)
    });
    if result.is_ok() {
        save(cx);
        cx.refresh_windows();
    }
    result
}

pub fn clear_tag_everywhere(id: &str, cx: &mut App) -> usize {
    if !cx.has_global::<TagsGlobal>() {
        return 0;
    }
    let removed = cx.update_global::<TagsGlobal, usize>(|g, _| g.0.clear_tag_everywhere(id));
    if removed > 0 {
        save(cx);
        cx.refresh_windows();
    }
    removed
}

pub fn delete_tag(id: &str, cx: &mut App) -> bool {
    if !cx.has_global::<TagsGlobal>() {
        return false;
    }
    let deleted = cx.update_global::<TagsGlobal, bool>(|g, _| g.0.delete_tag(id));
    if deleted {
        save(cx);
        cx.refresh_windows();
    }
    deleted
}

fn tag_error_message(err: &TagError) -> &'static str {
    match err {
        TagError::EmptyName => tr("Название тега не может быть пустым"),
        TagError::InvalidColor => tr("Цвет должен быть в формате HEX (6 символов)"),
        TagError::NotFound => tr("Тег не найден"),
    }
}

/// Recognizes a leading `tag:<name>` or `тег:<name>` filter token (case-insensitive
/// prefix) and returns the tag name up to the next whitespace.
pub fn parse_tag_filter(raw: &str) -> Option<&str> {
    let s = raw.trim();
    let rest = if s.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("tag:")) {
        &s[4..]
    } else if s.get(..7).is_some_and(|p| p.to_lowercase() == "тег:") {
        &s[7..]
    } else {
        return None;
    };
    let rest = rest.trim_start();
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let tag = rest[..end].trim_matches(|c| c == '\x22' || c == '\'');
    (!tag.is_empty()).then_some(tag)
}

/// Case-insensitive substring match of `query` against any assigned tag's name.
#[cfg(test)]
pub fn matches_tag_query(tags: &[TagDef], query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return false;
    }
    tags.iter().any(|t| t.name.to_lowercase().contains(&q))
}

/// Rewrites `тег:` filter tokens to `tag:` so `folderfox_core::tags::TagQuery`
/// understands them too; returns the input unchanged when there is no such token.
pub fn normalize_tag_prefixes(input: &str) -> String {
    if !input.to_lowercase().contains("тег:") {
        return input.to_string();
    }
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        let at_boundary = i == 0 || {
            let prev = chars[i - 1];
            !prev.is_alphanumeric() && prev != '_'
        };
        let is_ru_prefix = at_boundary
            && i + 4 <= chars.len()
            && matches!(chars[i], 'т' | 'Т')
            && matches!(chars[i + 1], 'е' | 'Е')
            && matches!(chars[i + 2], 'г' | 'Г')
            && chars[i + 3] == ':';
        if is_ru_prefix {
            out.push_str("tag:");
            i += 4;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

pub fn open_picker(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    let view = cx.new(|_| TagPickerModal { paths });
    window.open_centered(cx, move |dialog, _, _| {
        dialog.title(tr("Цветные теги")).w(crate::ui::s(360.)).child(view.clone())
    });
}

struct TagPickerModal {
    paths: Vec<PathBuf>,
}

impl Render for TagPickerModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let defs: Vec<TagDef> = cx
            .try_global::<TagsGlobal>()
            .map(|g| g.0.defs.clone())
            .unwrap_or_default();

        let mut list = v_flex().gap_2();
        for (i, def) in defs.into_iter().enumerate() {
            let checked = self.paths.iter().all(|p| {
                cx.try_global::<TagsGlobal>()
                    .is_some_and(|g| g.0.has_tag(p, &def.id))
            });
            let rgb_val = u32::from_str_radix(&def.color, 16).unwrap_or(0x3b82f6);
            let id = def.id.clone();
            list = list.child(
                h_flex()
                    .id(("tag-pick", i))
                    .gap_2()
                    .items_center()
                    .cursor_pointer()
                    .child(Checkbox::new(("tag-chk", i)).checked(checked))
                    .child(div().w(crate::ui::s(12.)).h(crate::ui::s(12.)).rounded_full().bg(gpui_kit::rgb(rgb_val)))
                    .child(div().text_sm().child(shown_name(&def)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let paths = this.paths.clone();
                        let all_set = paths.iter().all(|p| {
                            cx.try_global::<TagsGlobal>()
                                .is_some_and(|g| g.0.has_tag(p, &id))
                        });
                        if cx.has_global::<TagsGlobal>() {
                            let g = cx.global_mut::<TagsGlobal>();
                            for p in &paths {
                                let has = g.0.has_tag(p, &id);
                                if all_set == has {
                                    g.0.toggle(p, &id);
                                }
                            }
                        }
                        save(cx);
                        cx.refresh_windows();
                        cx.notify();
                    })),
            );
        }

        v_flex()
            .gap_3()
            .child(list)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("tag-manage")
                            .small()
                            .ghost()
                            .label(tr("Управлять тегами…"))
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                                open_manager(window, cx);
                            }),
                    )
                    .child(
                        Button::new("tag-close")
                            .small()
                            .primary()
                            .label(tr("Готово"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    }
}

/// Opens the Tag Manager dialog (create, rename, recolor, clear everywhere, delete).
pub fn open_manager(window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| TagManagerModal::new(window, cx));
    window.open_centered(cx, move |dialog, _, _| {
        dialog
            .title(tr("Управление тегами"))
            .w(crate::ui::s(460.))
            .child(view.clone())
    });
}

struct TagManagerModal {
    new_name: Entity<InputState>,
    new_color: String,
    editing_id: Option<String>,
    edit_input: Option<Entity<InputState>>,
    edit_sub: Option<Subscription>,
    color_open_id: Option<String>,
    error: Option<String>,
    _subs: Vec<Subscription>,
}

impl TagManagerModal {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let new_name = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название тега")));
        let sub = cx.subscribe_in(&new_name, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.submit_create(window, cx);
            }
        });
        Self {
            new_name,
            new_color: TAG_PALETTE[6].to_string(),
            editing_id: None,
            edit_input: None,
            edit_sub: None,
            color_open_id: None,
            error: None,
            _subs: vec![sub],
        }
    }

    fn submit_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_name.read(cx).value().to_string();
        match create_tag(&name, &self.new_color, cx) {
            Ok(_) => {
                self.error = None;
                self.new_name.update(cx, |s, cx| s.set_value("", window, cx));
                cx.notify();
            }
            Err(err) => {
                self.error = Some(tag_error_message(&err).to_string());
                cx.notify();
            }
        }
    }

    fn begin_rename(&mut self, id: String, current_name: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder(tr("Название тега"));
            state.set_value(current_name, window, cx);
            state
        });
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.commit_rename(cx);
            }
        });
        self.editing_id = Some(id);
        self.edit_input = Some(input);
        self.edit_sub = Some(sub);
        self.color_open_id = None;
        self.error = None;
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let (Some(id), Some(input)) = (self.editing_id.clone(), self.edit_input.clone()) else {
            return;
        };
        let next = input.read(cx).value().to_string();
        match rename_tag(&id, &next, cx) {
            Ok(()) => {
                self.editing_id = None;
                self.edit_input = None;
                self.edit_sub = None;
                self.error = None;
                cx.notify();
            }
            Err(err) => {
                self.error = Some(tag_error_message(&err).to_string());
                cx.notify();
            }
        }
    }

    fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        self.editing_id = None;
        self.edit_input = None;
        self.edit_sub = None;
        self.error = None;
        cx.notify();
    }

    fn render_palette(
        &self,
        id_prefix: &'static str,
        selected_hex: &str,
        on_pick: impl Fn(&mut Self, &'static str, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let on_pick = std::rc::Rc::new(on_pick);
        let ring = cx.theme().foreground;
        let mut row = h_flex().gap_1p5().flex_wrap().items_center();
        for (idx, &hex) in TAG_PALETTE.iter().enumerate() {
            let rgb_val = u32::from_str_radix(hex, 16).unwrap_or(0x3b82f6);
            let active = selected_hex.eq_ignore_ascii_case(hex);
            let cb = on_pick.clone();
            row = row.child(
                div()
                    .id((id_prefix, idx))
                    .w(crate::ui::s(18.))
                    .h(crate::ui::s(18.))
                    .rounded_full()
                    .bg(gpui_kit::rgb(rgb_val))
                    .cursor_pointer()
                    .when(active, |d| d.border_2().border_color(ring))
                    .on_click(cx.listener(move |this, _, _, cx| cb(this, hex, cx))),
            );
        }
        row
    }
}

impl Render for TagManagerModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (defs, counts) = cx
            .try_global::<TagsGlobal>()
            .map(|g| (g.0.defs.clone(), g.0.counts()))
            .unwrap_or_default();
        let theme = cx.theme();
        let (border, muted, danger) = (theme.border, theme.muted_foreground, theme.danger);

        let mut list = v_flex().gap_1p5();
        if defs.is_empty() {
            list = list.child(div().text_sm().text_color(muted).child(tr("Нет тегов")));
        } else {
            for (i, def) in defs.into_iter().enumerate() {
                let rgb_val = u32::from_str_radix(&def.color, 16).unwrap_or(0x3b82f6);
                let count = counts.get(&def.id).copied().unwrap_or(0);
                let display_name = shown_name(&def);
                let is_editing = self.editing_id.as_deref() == Some(def.id.as_str());
                let is_coloring = self.color_open_id.as_deref() == Some(def.id.as_str());

                let id_for_color_toggle = def.id.clone();
                let id_for_rename = def.id.clone();
                let name_for_rename = display_name.clone();
                let id_for_clear = def.id.clone();
                let id_for_delete = def.id.clone();

                let mut item = v_flex()
                    .gap_1p5()
                    .p_1p5()
                    .rounded_md()
                    .border_1()
                    .border_color(border);

                let mut row = h_flex().gap_2().items_center();
                row = row.child(
                    div()
                        .id(("tm-swatch", i))
                        .w(crate::ui::s(16.))
                        .h(crate::ui::s(16.))
                        .rounded_full()
                        .flex_shrink_0()
                        .cursor_pointer()
                        .bg(gpui_kit::rgb(rgb_val))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.color_open_id.as_deref() == Some(id_for_color_toggle.as_str()) {
                                this.color_open_id = None;
                            } else {
                                this.color_open_id = Some(id_for_color_toggle.clone());
                            }
                            cx.notify();
                        })),
                );

                if is_editing && let Some(input) = self.edit_input.clone() {
                    row = row
                        .child(div().flex_1().min_w_0().child(Input::new(&input)))
                        .child(
                            Button::new(("tm-save", i))
                                .xsmall()
                                .primary()
                                .label(tr("Сохранить"))
                                .on_click(cx.listener(|this, _, _, cx| this.commit_rename(cx))),
                        )
                        .child(
                            Button::new(("tm-cancel", i))
                                .xsmall()
                                .ghost()
                                .label(tr("Отмена"))
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_rename(cx))),
                        );
                } else {
                    row = row
                        .child(div().flex_1().min_w_0().truncate().text_sm().child(display_name))
                        .when(count > 0, |d| {
                            d.child(div().flex_shrink_0().text_xs().text_color(muted).child(count.to_string()))
                        })
                        .child(
                            Button::new(("tm-rename", i))
                                .xsmall()
                                .ghost()
                                .tooltip(tr("Переименовать"))
                                .icon(Lucide::Pencil)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.begin_rename(
                                        id_for_rename.clone(),
                                        name_for_rename.clone(),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(("tm-clear", i))
                                .xsmall()
                                .ghost()
                                .disabled(count == 0)
                                .tooltip(tr("Снять со всех файлов"))
                                .icon(Lucide::X)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    clear_tag_everywhere(&id_for_clear, cx);
                                    this.error = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("tm-delete", i))
                                .xsmall()
                                .ghost()
                                .tooltip(tr("Удалить тег"))
                                .icon(Lucide::Trash)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    delete_tag(&id_for_delete, cx);
                                    if this.editing_id.as_deref() == Some(id_for_delete.as_str()) {
                                        this.editing_id = None;
                                        this.edit_input = None;
                                    }
                                    if this.color_open_id.as_deref() == Some(id_for_delete.as_str()) {
                                        this.color_open_id = None;
                                    }
                                    this.error = None;
                                    cx.notify();
                                })),
                        );
                }

                item = item.child(row);
                if is_coloring {
                    let id_for_pick = def.id.clone();
                    item = item.child(
                        h_flex()
                            .pl(crate::ui::s(24.))
                            .gap_2()
                            .items_center()
                            .child(div().text_xs().text_color(muted).child(tr("Цвет")))
                            .child(self.render_palette(
                                "tm-recolor",
                                &def.color,
                                move |this, hex, cx| {
                                    if let Err(err) = recolor_tag(&id_for_pick, hex, cx) {
                                        this.error = Some(tag_error_message(&err).to_string());
                                    } else {
                                        this.error = None;
                                        this.color_open_id = None;
                                    }
                                    cx.notify();
                                },
                                cx,
                            )),
                    );
                }
                list = list.child(item);
            }
        }

        let create_section = v_flex()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(border)
            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(tr("Новый тег")))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.new_name)))
                    .child(
                        Button::new("tm-create")
                            .small()
                            .primary()
                            .label(tr("Создать"))
                            .on_click(cx.listener(|this, _, window, cx| this.submit_create(window, cx))),
                    ),
            )
            .child(self.render_palette(
                "tm-new-color",
                &self.new_color,
                |this, hex, cx| {
                    this.new_color = hex.to_string();
                    this.error = None;
                    cx.notify();
                },
                cx,
            ));

        v_flex()
            .gap_3()
            .child(list)
            .child(create_section)
            .when_some(self.error.clone(), |d, err| {
                d.child(div().text_xs().text_color(danger).child(err))
            })
            .child(
                h_flex().justify_end().child(
                    Button::new("tm-close")
                        .small()
                        .label(tr("Готово"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: `super::*` would pull in gpui's `test` attribute macro.
    use super::remap_store;
    use folderfox_core::tags::TagStore;
    use std::path::{Path, PathBuf};

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn queue_applies_batches_in_order_and_swaps() {
        let mut store = TagStore::default();
        store.toggle(Path::new("/d/a"), "red");
        store.toggle(Path::new("/d/b"), "blue");
        // One batch swapping a and b, then a second batch moving b to c.
        // (The global queue is shared with other tests running in parallel,
        // so the batches are built locally; queue_moves/take_pending only
        // push and drain a Vec.)
        let batches = vec![vec![(p("/d/a"), p("/d/b")), (p("/d/b"), p("/d/a"))], vec![(p("/d/b"), p("/d/c"))]];
        for b in &batches {
            remap_store(&mut store, b);
        }
        assert!(store.has_tag(Path::new("/d/a"), "blue"));
        assert!(store.has_tag(Path::new("/d/c"), "red"));
        assert!(!store.has_tag(Path::new("/d/b"), "red"));
    }

    #[test]
    fn parses_tag_filters_in_both_languages() {
        use super::{normalize_tag_prefixes, parse_tag_filter};
        assert_eq!(parse_tag_filter("tag:Review"), Some("Review"));
        assert_eq!(parse_tag_filter("  TAG:Review  "), Some("Review"));
        assert_eq!(parse_tag_filter("тег:Важное"), Some("Важное"));
        assert_eq!(parse_tag_filter("ТЕГ:Важное"), Some("Важное"));
        assert_eq!(parse_tag_filter("tag:work report"), Some("work"));
        assert_eq!(parse_tag_filter("tag:\"work\""), Some("work"));
        assert_eq!(parse_tag_filter("tag:"), None);
        assert_eq!(parse_tag_filter("report tag:work"), None);
        assert_eq!(parse_tag_filter("plain filter"), None);

        assert_eq!(normalize_tag_prefixes("тег:Важное"), "tag:Важное");
        assert_eq!(normalize_tag_prefixes("-тег:Важное text"), "-tag:Важное text");
        assert_eq!(normalize_tag_prefixes("tag:red work"), "tag:red work");
    }

    #[test]
    fn normalizes_ru_tag_prefix_inside_parentheses_brackets_and_bang() {
        use super::normalize_tag_prefixes;
        assert_eq!(
            normalize_tag_prefixes("(тег:Важное OR тег:Архив)"),
            "(tag:Важное OR tag:Архив)"
        );
        assert_eq!(normalize_tag_prefixes("[тег:Важное]"), "[tag:Важное]");
        assert_eq!(normalize_tag_prefixes("!тег:Архив"), "!tag:Архив");
        assert_eq!(
            normalize_tag_prefixes("(ТЕГ:Важное OR !тег:Архив)"),
            "(tag:Важное OR !tag:Архив)"
        );
    }

    #[test]
    fn matches_tag_query_is_case_insensitive_substring() {
        use super::matches_tag_query;
        use folderfox_core::tags::TagDef;
        let tags = vec![
            TagDef { id: "red".into(), name: "Review".into(), color: "ef4444".into() },
            TagDef { id: "blue".into(), name: "Важное".into(), color: "3b82f6".into() },
        ];
        assert!(matches_tag_query(&tags, "review"));
        assert!(matches_tag_query(&tags, "REV"));
        assert!(matches_tag_query(&tags, "важ"));
        assert!(matches_tag_query(&tags, "Важное"));
        assert!(!matches_tag_query(&tags, "blue"));
        assert!(!matches_tag_query(&tags, ""));
        assert!(!matches_tag_query(&[], "review"));
    }
}
