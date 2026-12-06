//! Settings dialog (Ctrl+,): every command with its keys; click a key or "+"
//! and press the new combination to rebind it.

use crate::i18n::{tr, trf};
use std::rc::Rc;
use std::sync::Arc;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::keymap;

#[path = "settings_schema.rs"]
mod schema;
pub use schema::*;


/// The key being recorded: a command and which of its keys (None = a new one).
#[derive(Clone, Copy, PartialEq)]
struct Capture {
    id: &'static str,
    index: Option<usize>,
}

/// Logical size of the icons in the icon pack preview.
const PACK_PREVIEW_PX: u32 = 32;

/// A font family row of the font pickers; `None` = the theme's own font.
#[derive(Clone)]
struct FontItem {
    name: Option<SharedString>,
    label: SharedString,
}

impl gpui_kit::component::select::SelectItem for FontItem {
    type Value = Option<SharedString>;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.name
    }

    /// Each family is drawn in its own face.
    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let row = div().child(self.label.clone());
        match &self.name {
            Some(n) => row.font_family(n.clone()),
            None => row,
        }
    }
}

type FontSelect = Entity<gpui_kit::component::select::SelectState<gpui_kit::component::select::SearchableVec<FontItem>>>;

/// The two font pickers of the appearance tab, made at first render.
struct FontPickers {
    ui: FontSelect,
    mono: FontSelect,
    _subs: Vec<Subscription>,
}

pub struct SettingsView {
    /// Interface / monospace font pickers (installed families are listed once).
    fonts: Option<FontPickers>,
    /// 0 = keys, 1 = appearance, 2 = preview, 3 = about.
    tab: usize,
    /// The main window, for folders opened from here.
    workspace: WeakEntity<crate::workspace::Workspace>,
    /// External programs looked up when the about tab is opened.
    about_tools: Vec<crate::about::Tool>,
    about_loading: bool,
    index_status: Option<crate::index::Status>,
    index_config: Option<crate::index::Config>,
    mft_status: Option<crate::mft_build::MftState>,
    /// FolderFox is the default file manager (None while checking) and the
    /// outcome of the last set/restore.
    default_fm: Option<bool>,
    default_note: Option<SharedString>,
    filter: Entity<InputState>,
    /// Search over all settings (top of the side bar).
    query_input: Entity<InputState>,
    /// While a search runs, `toggle_row` and `settings_card` hand their
    /// matching elements over here instead of drawing them in place.
    found: std::cell::RefCell<Option<Vec<(usize, AnyElement)>>>,
    /// The section being collected for `found`.
    found_tab: std::cell::Cell<usize>,
    /// The lowercased query while collecting.
    found_query: std::cell::RefCell<String>,
    /// Terminal command field of the appearance tab.
    terminal_input: Entity<InputState>,
    /// Optional update mirror / proxy URL input.
    mirror_input: Entity<InputState>,
    /// Path to ffmpeg for conversions (empty = from PATH).
    ffmpeg_input: Entity<InputState>,
    /// Status text of the manual update check button.
    update_note: Option<SharedString>,
    update_checking: bool,
    capture: Option<Capture>,
    message: Option<SharedString>,
    /// Colour pickers of the appearance tab by role ("accent", "bg"...),
    /// made at first render; cleared when the colours change elsewhere.
    pickers: std::collections::HashMap<&'static str, (Entity<ColorPickerState>, Subscription)>,
    /// Interface scale being dragged (applied on release: each step would
    /// lay out the whole window again, the slider included).
    scale_pending: Rc<std::cell::Cell<Option<f32>>>,
    /// Name for "Export theme", the result line of the buttons below the
    /// palettes, user languages and the theme/language files rejected.
    theme_name: Entity<InputState>,
    look_note: Option<SharedString>,
    langs: Vec<(String, String)>,
    scan_errors: Vec<String>,
    /// Icon pack previews rendered in the background, by canonical pack
    /// setting; valid for `pack_preview_gen` of `icon_theme::generation()`.
    pack_preview: std::collections::HashMap<String, Vec<Option<Arc<RenderImage>>>>,
    pack_preview_pending: std::collections::HashSet<String>,
    pack_preview_gen: u64,
    /// The pack button under the mouse (its preview is shown instead of the selected one's).
    pack_hover: Option<String>,
    /// Redraws the index status while a build runs.
    _index_poll: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(workspace: WeakEntity<crate::workspace::Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Найти команду")));
        let terminal_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(tr("Терминал (пусто — автоматически)"));
            st.set_value(General::get(cx).terminal, window, cx);
            st
        });
        let mirror_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(tr("Зеркало / прокси URL (необязательно)"));
            st.set_value(General::get(cx).update_mirror, window, cx);
            st
        });
        let ffmpeg_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(tr("Путь к ffmpeg (пусто — найти в PATH)"));
            st.set_value(General::get(cx).convert.ffmpeg, window, cx);
            st
        });
        let query_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Поиск по настройкам")));
        let view = cx.entity().downgrade();
        let subs = vec![
            cx.subscribe(&query_input, |_, _, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    cx.notify();
                }
            }),
            cx.subscribe(&ffmpeg_input, |_, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    let mut general = General::get(cx);
                    if general.convert.ffmpeg != text {
                        general.convert.ffmpeg = text;
                        set_general(general, cx);
                    }
                }
            }),
            cx.subscribe(&terminal_input, |this, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    let general = General::get(cx);
                    if general.terminal != text {
                        set_general(General { terminal: text, ..general }, cx);
                    }
                    let _ = this;
                }
            }),
            cx.subscribe(&mirror_input, |this, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    let general = General::get(cx);
                    if general.update_mirror != text {
                        set_general(General { update_mirror: text, ..general }, cx);
                    }
                    let _ = this;
                }
            }),

            cx.observe_global_in::<General>(window, |this, window, cx| {
                this.filter.update(cx, |f, cx| f.set_placeholder(tr("Найти команду"), window, cx));
            }),
            cx.subscribe(&filter, |_, _, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    cx.notify();
                }
            }),
            // While recording, take every keystroke before any key binding
            // sees it, so even Tab, Esc or keys already in use can be assigned.
            // Plain Esc outside recording closes the full-window settings view.
            cx.intercept_keystrokes({
                let ws = workspace.clone();
                move |ev, window, cx| {
                    let recording = view.read_with(cx, |v, _| v.capture.is_some()).unwrap_or(false);
                    if !recording {
                        if ev.keystroke.key == "escape" && !ev.keystroke.modifiers.modified() {
                            cx.stop_propagation();
                            let _ = ws.update(cx, |ws, cx| ws.close_settings(window, cx));
                        }
                        return;
                    }
                    if ev.keystroke.is_modifier_key() {
                        return;
                    }
                    cx.stop_propagation();
                    let keystroke = ev.keystroke.clone();
                    let _ = view.update(cx, |v, cx| v.on_captured(keystroke, cx));
                }
            }),
        ];
        // User themes and languages are re-read whenever the settings open.
        let mut scan_errors = crate::themes::scan_user();
        let (langs, lang_errors) = crate::i18n::user_languages();
        scan_errors.extend(lang_errors);
        let theme_name = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название темы")));
        // xdg-mime / reg take a moment: ask in the background.
        cx.spawn(async move |this, cx| {
            let is = cx.background_spawn(async { crate::defaultfm::is_default() }).await;
            let _ = this.update(cx, |this, cx| {
                this.default_fm = Some(is);
                cx.notify();
            });
        })
        .detach();
        // Refresh index snapshot off the UI thread so render stays allocation/disk-free.
        cx.spawn(async move |this, cx| {
            let (st, cfg, mft) = cx
                .background_spawn(async {
                    (crate::index::status(), crate::index::config(), crate::mft_build::state())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.index_status = Some(st);
                this.index_config = Some(cfg);
                this.mft_status = Some(mft);
                cx.notify();
            });
        })
        .detach();
        Self {
            tab: 0,
            workspace,
            about_tools: Vec::new(),
            about_loading: false,
            index_status: None,
            index_config: None,
            mft_status: None,
            default_fm: None,
            default_note: None,
            filter,
            query_input,
            found: Default::default(),
            found_tab: Default::default(),
            found_query: Default::default(),
            terminal_input,
            mirror_input,
            ffmpeg_input,
            update_note: crate::updater::status_notice().map(SharedString::from),
            update_checking: false,
            capture: None,
            message: None,
            pickers: Default::default(),
            scale_pending: Default::default(),
            theme_name,
            look_note: None,
            langs,
            scan_errors,
            pack_preview: Default::default(),
            pack_preview_pending: Default::default(),
            pack_preview_gen: 0,
            pack_hover: None,
            fonts: None,
            _index_poll: None,
            _subs: subs,
        }
    }

    /// Starts rendering the preview of icon pack `value` unless it is cached
    /// or on its way; the work happens off the UI thread.
    fn ensure_pack_preview(&mut self, value: &str, cx: &mut Context<Self>) {
        let generation = crate::icon_theme::generation();
        if self.pack_preview_gen != generation {
            self.pack_preview_gen = generation;
            self.pack_preview.clear();
            self.pack_preview_pending.clear();
        }
        if self.pack_preview.contains_key(value) || !self.pack_preview_pending.insert(value.to_string()) {
            return;
        }
        let key = value.to_string();
        cx.spawn(async move |this, cx| {
            let setting = key.clone();
            let images = cx
                .background_spawn(async move { crate::icon_theme::preview_images(&setting, PACK_PREVIEW_PX) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.pack_preview_gen == generation {
                    this.pack_preview_pending.remove(&key);
                    this.pack_preview.insert(key, images);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn start_capture(&mut self, id: &'static str, index: Option<usize>, cx: &mut Context<Self>) {
        self.capture = Some(Capture { id, index });
        self.message = None;
        cx.notify();
    }

    fn on_captured(&mut self, ks: Keystroke, cx: &mut Context<Self>) {
        let Some(capture) = self.capture.take() else { return };
        let plain = !ks.modifiers.modified();
        if plain && ks.key == "escape" {
            cx.notify();
            return;
        }
        let Some(key) = keymap::keystroke_string(&ks) else { return };
        let mut keys = keymap::keys(capture.id, cx);
        match capture.index {
            Some(i) if i < keys.len() => keys[i] = key.clone(),
            _ => keys.push(key.clone()),
        }
        let mut seen = std::collections::HashSet::new();
        keys.retain(|k| seen.insert(k.clone()));
        let taken = keymap::set(capture.id, keys, cx);
        self.message = (!taken.is_empty()).then(|| {
            trf("{} больше не делает: {}", &[&keymap::display(&key), &taken.join(", ")]).into()
        });
        cx.notify();
    }

    fn remove_key(&mut self, id: &'static str, index: usize, cx: &mut Context<Self>) {
        let mut keys = keymap::keys(id, cx);
        if index < keys.len() {
            keys.remove(index);
            keymap::set(id, keys, cx);
        }
        self.capture = None;
        cx.notify();
    }
}

/// Section names by tab, as in the side bar.
const SECTION_TITLES: [&str; 8] = [
    "Общие",
    "Внешний вид",
    "Интерфейс и модули",
    "Система и интеграция",
    "Предпросмотр",
    "Поиск и индекс",
    "Горячие клавиши",
    "О программе",
];

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, sidebar_bg, border, accent, fg, muted, primary) = (
            theme.background,
            theme.sidebar,
            theme.border,
            theme.accent,
            theme.foreground,
            theme.muted_foreground,
            theme.primary,
        );

        let nav_items: [(usize, &'static str, AnyElement); 8] = [
            (0, tr("Общие"), Icon::new(Lucide::SlidersHorizontal).size_4().text_color(if self.tab == 0 { primary } else { muted }).into_any_element()),
            (1, tr("Внешний вид"), Icon::new(Lucide::Eye).size_4().text_color(if self.tab == 1 { primary } else { muted }).into_any_element()),
            (2, tr("Интерфейс и модули"), Icon::new(Lucide::LayoutGrid).size_4().text_color(if self.tab == 2 { primary } else { muted }).into_any_element()),
            (3, tr("Система и интеграция"), Icon::new(IconName::Settings).size_4().text_color(if self.tab == 3 { primary } else { muted }).into_any_element()),
            (4, tr("Предпросмотр"), Icon::new(Lucide::ScanEye).size_4().text_color(if self.tab == 4 { primary } else { muted }).into_any_element()),
            (5, tr("Поиск и индекс"), Icon::new(Lucide::Search).size_4().text_color(if self.tab == 5 { primary } else { muted }).into_any_element()),
            (6, tr("Горячие клавиши"), Icon::new(Lucide::Command).size_4().text_color(if self.tab == 6 { primary } else { muted }).into_any_element()),
            (7, tr("О программе"), Icon::new(Lucide::Info).size_4().text_color(if self.tab == 7 { primary } else { muted }).into_any_element()),
        ];

        let mut nav = v_flex()
            .w(crate::ui::s(240.))
            .h_full()
            .flex_shrink_0()
            .bg(sidebar_bg)
            .border_r_1()
            .border_color(border)
            .p_3()
            .gap_1()
            .child(
                h_flex()
                    .pb_3()
                    .mb_1()
                    .border_b_1()
                    .border_color(border)
                    .justify_between()
                    .items_center()
                    .child(
                        Button::new("settings-back")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .label(tr("Назад к файлам"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let _ = this.workspace.update(cx, |ws, cx| ws.close_settings(window, cx));
                            })),
                    ),
            )
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(tr("Настройки")),
            )
            .child(div().pb_2().child(Input::new(&self.query_input).small().cleanable(true)));

        let searching = !self.query_input.read(cx).value().trim().is_empty();
        for (ix, label, icon) in nav_items {
            let active = self.tab == ix && !searching;
            nav = nav.child(
                h_flex()
                    .id(("set-nav", ix))
                    .px_2p5()
                    .py_1p5()
                    .gap_2p5()
                    .rounded_md()
                    .items_center()
                    .cursor_pointer()
                    .border_l_2()
                    .border_color(if active { primary } else { transparent_black() })
                    .bg(if active { accent } else { transparent_black() })
                    .hover(move |s| s.bg(accent))
                    .text_sm()
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { fg } else { muted })
                    .child(icon)
                    .child(div().truncate().child(label))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.query_input.update(cx, |i, cx| i.set_value("", window, cx));
                        this.tab = ix;
                        this.capture = None;
                        if ix == 7 && this.about_tools.is_empty() && !this.about_loading {
                            this.about_loading = true;
                            cx.spawn(async move |this, cx| {
                                let tools = cx.background_spawn(async { crate::about::detect() }).await;
                                let _ = this.update(cx, |this, cx| {
                                    this.about_tools = tools;
                                    this.about_loading = false;
                                    cx.notify();
                                });
                            })
                            .detach();
                        }
                        cx.notify();
                    })),
            );
        }

        let query = self.query_input.read(cx).value().trim().to_lowercase();
        let (page_title, content): (&'static str, AnyElement) = if !query.is_empty() {
            (tr("Поиск по настройкам"), self.render_search_results(&query, window, cx))
        } else {
            match self.tab {
            0 => (tr("Общие"), self.render_general_section(cx).into_any_element()),
            1 => (tr("Внешний вид"), self.render_appearance(window, cx).into_any_element()),
            2 => (tr("Интерфейс и модули"), self.render_interface_section(cx).into_any_element()),
            3 => (tr("Система и интеграция"), self.render_system_section(cx).into_any_element()),
            4 => (tr("Предпросмотр"), self.render_preview(cx).into_any_element()),
            5 => (tr("Поиск и индекс"), self.render_search_section(cx).into_any_element()),
            6 => (tr("Горячие клавиши"), self.render_keys(cx).into_any_element()),
            _ => (tr("О программе"), crate::about::render(&self.about_tools, cx).into_any_element()),
            }
        };

        h_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            // A click anywhere first takes the focus out of the text fields;
            // a click into a field focuses it again right after.
            .capture_any_mouse_down(|_, window, cx| window.blur(cx))
            .child(nav)
            .child(
                div()
                    .id(("settings-body-scroll", self.tab))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .px_8()
                    .py_6()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(crate::ui::s(860.))
                            .gap_4()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .pb_2()
                                    .border_b_1()
                                    .border_color(border)
                                    .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(page_title))
                                    .child(div().text_xs().text_color(muted).child("Esc")),
                            )
                            .child(content),
                    ),
            )
            .into_any_element()
    }
}

impl SettingsView {
    /// The colour picker of `role` ("accent" or a `themes::ROLES` key),
    /// made with `value` the first time.
    fn picker(&mut self, role: &'static str, value: Hsla, window: &mut Window, cx: &mut Context<Self>) -> Entity<ColorPickerState> {
        if let Some((state, _)) = self.pickers.get(role) {
            return state.clone();
        }
        let state = cx.new(|cx| ColorPickerState::new(window, cx).default_value(value));
        let sub = cx.subscribe_in(&state, window, move |_, _, ev: &ColorPickerEvent, window, cx| {
            let ColorPickerEvent::Change(Some(c)) = ev else { return };
            let mut a = cx.try_global::<Appearance>().cloned().unwrap_or_default();
            let hex = crate::themes::hex(*c);
            if role == "accent" {
                a.accent = Some(hex);
            } else {
                let mode = if cx.theme().mode.is_dark() { "dark" } else { "light" };
                a.colors.insert(format!("{mode}.{role}"), hex);
            }
            apply_appearance(a, Some(window), cx);
        });
        self.pickers.insert(role, (state.clone(), sub));
        state
    }

    /// Makes the font pickers on first use; the installed families are read once.
    fn ensure_fonts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::select::{SearchableVec, SelectEvent, SelectState};
        if self.fonts.is_some() {
            return;
        }
        let current = cx.try_global::<Appearance>().cloned().unwrap_or_default();
        let mut items = vec![FontItem { name: None, label: tr("Как в теме").into() }];
        items.extend(cx.text_system().all_font_names().into_iter().filter(|n| !n.is_empty()).map(|n| FontItem {
            name: Some(n.clone().into()),
            label: n.into(),
        }));
        let mut subs = Vec::new();
        let mut make = |own: &Option<String>, mono: bool, window: &mut Window, cx: &mut Context<Self>| {
            let row = own.as_ref().and_then(|f| items.iter().position(|i| i.name.as_deref() == Some(f.as_str()))).unwrap_or(0);
            let list = items.clone();
            let state = cx.new(|cx| {
                SelectState::new(SearchableVec::new(list), Some(gpui_kit::component::IndexPath::default().row(row)), window, cx)
                    .searchable(true)
            });
            subs.push(cx.subscribe_in(&state, window, move |_, _, ev: &SelectEvent<SearchableVec<FontItem>>, window, cx| {
                let SelectEvent::Confirm(v) = ev;
                let name = v.clone().flatten().map(|n| n.to_string());
                let mut a = cx.try_global::<Appearance>().cloned().unwrap_or_default();
                if mono {
                    a.mono_font = name;
                } else {
                    a.ui_font = name;
                }
                apply_appearance(a, Some(window), cx);
            }));
            state
        };
        let ui = make(&current.ui_font, false, window, cx);
        let mono = make(&current.mono_font, true, window, cx);
        self.fonts = Some(FontPickers { ui, mono, _subs: subs });
    }

    /// Status and buttons for "default file manager".
    fn render_default_fm(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let status = match self.default_fm {
            None => tr("проверяю…"),
            Some(true) => tr("Папки открываются в FolderFox."),
            Some(false) => tr("Папки открываются другой программой."),
        };
        let act = |restore: bool| {
            cx.listener(move |this: &mut Self, _, _, cx| {
                this.default_note = Some(tr("подождите…").into());
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let (result, is) = cx
                        .background_spawn(async move {
                            let r = if restore { crate::defaultfm::restore() } else { crate::defaultfm::set() };
                            (r, crate::defaultfm::is_default())
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.default_fm = Some(is);
                        this.default_note = Some(match result {
                            Ok(()) if restore => tr("Прежняя программа возвращена.").into(),
                            Ok(()) => tr("Готово: папки будут открываться в FolderFox.").into(),
                            Err(e) => trf("Не получилось: {}", &[&e]).into(),
                        });
                        cx.notify();
                    });
                })
                .detach();
            })
        };
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().text_xs().text_color(muted).child(status))
                    .child(
                        Button::new("default-fm-set")
                            .small()
                            .label(tr("Сделать по умолчанию"))
                            .disabled(self.default_fm == Some(true))
                            .on_click(act(false)),
                    )
                    .child(Button::new("default-fm-restore").small().label(tr("Вернуть как было")).on_click(act(true))),
            )
            .children(self.default_note.clone().map(|n| div().text_xs().text_color(muted).child(n)))
            .child(div().text_xs().text_color(muted).child(if cfg!(windows) {
                tr("Только для вашей учётной записи; Win+E по-прежнему открывает Проводник.")
            } else {
                tr("Через xdg-mime (inode/directory); браузеры и другие программы откроют папки в FolderFox.")
            }))
    }

    /// Opens (creating it) a user-files folder in a new tab of FolderFox itself
    /// (not through the system: that may be FolderFox again, as a second
    /// window) and closes the settings; errors go to the note.
    fn open_folder(&mut self, dir: Option<std::path::PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let result = dir.ok_or_else(|| "no config dir".to_string()).and_then(|d| {
            std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
            Ok(d)
        });
        match result {
            Ok(d) => {
                let opened = self.workspace.update(cx, |ws, cx| {
                    ws.close_settings(window, cx);
                    ws.open_tab(d, window, cx);
                });
                if opened.is_ok() {
                    return;
                }
            }
            Err(e) => self.look_note = Some(trf("Не удалось открыть: {}", &[&e]).into()),
        }
        cx.notify();
    }

    /// Buttons for theme files, the result line and rejected files.
    fn render_theme_files(&mut self, dark: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let name = self.theme_name.clone();
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().w(crate::ui::s(180.)).child(Input::new(&name)))
                    .child(Button::new("theme-export").small().label(tr("Экспорт темы…")).on_click(cx.listener(
                        move |this, _, window, cx| {
                            let typed = this.theme_name.read(cx).value().trim().to_string();
                            let name = if typed.is_empty() { crate::themes::next_name() } else { typed };
                            let t = cx.theme();
                            let colors = crate::themes::base_of(t).map(crate::themes::rgb_u32);
                            let accent = Some(crate::themes::rgb_u32(t.primary));
                            this.look_note = Some(match crate::themes::export(&name, dark, colors, accent) {
                                Ok(p) => trf("Сохранено: {}", &[&p.display()]),
                                Err(e) => trf("Не удалось сохранить: {}", &[&e]),
                            }
                            .into());
                            this.scan_errors = crate::themes::scan_user();
                            this.theme_name.update(cx, |i, cx| i.set_value("", window, cx));
                            cx.notify();
                        },
                    )))
                    .child(Button::new("theme-folder").small().ghost().label(tr("Открыть папку тем")).on_click(
                        cx.listener(|this, _, window, cx| {
                            this.open_folder(crate::themes::user_dir(), window, cx);
                        }),
                    )),
            )
            .when_some(self.look_note.clone(), |d, n| d.child(div().text_xs().text_color(muted).child(n)))
            .children(
                self.scan_errors.iter().take(5).map(|e| div().text_xs().text_color(cx.theme().danger).child(trf("Пропущен файл {}", &[e]))),
            )
    }

    fn render_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = cx.try_global::<Appearance>().cloned().unwrap_or_default();
        let theme = cx.theme();
        let (muted, border, primary, fg) = (theme.muted_foreground, theme.border, theme.primary, theme.foreground);
        let dark = theme.mode.is_dark();
        let base = crate::themes::base_of(theme);
        let mode_key = if dark { "dark" } else { "light" };
        let mut modes = h_flex().gap_1();
        for (i, (mode, label)) in [("system", tr("Как в системе")), ("light", tr("Светлая")), ("dark", tr("Тёмная"))]
            .into_iter()
            .enumerate()
        {
            let on = current.mode == mode || (mode == "system" && current.mode.is_empty());
            let next = Appearance { mode: mode.to_string(), ..current.clone() };
            modes = modes.child(Button::new(("mode", i)).small().label(label).selected(on).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.pickers.clear();
                    apply_appearance(next.clone(), Some(window), cx)
                },
            )));
        }

        // Ready palettes of the mode shown, the theme's own first.
        let own_colors = |a: &Appearance| {
            let mut a = a.clone();
            a.colors.retain(|k, _| !k.starts_with(&format!("{mode_key}.")));
            a
        };
        let mut palettes = h_flex().gap_2().flex_wrap();
        // (key, name, colours, accent of a user theme)
        type Choice = (Option<String>, SharedString, Option<[u32; 6]>, Option<u32>);
        let choices: Vec<Choice> = std::iter::once((None, tr("Стандартная").into(), None, None))
            .chain(
                crate::themes::PRESETS
                    .iter()
                    .filter(|p| p.dark == dark)
                    .map(|p| (Some(p.key.to_string()), tr(p.name).into(), Some(p.colors), None)),
            )
            .chain(crate::themes::user_themes(dark).into_iter().map(|t| {
                (Some(format!("{}{}", crate::themes::USER_PREFIX, t.name)), t.name.into(), Some(t.colors), t.accent)
            }))
            .collect();
        for (i, (key, name, colors, accent)) in choices.into_iter().enumerate() {
            let on = current.preset_of(dark) == key.as_deref();
            let mut next = own_colors(&current);
            if dark {
                next.dark_preset = key;
            } else {
                next.light_preset = key;
            }
            if let Some(a) = accent {
                next.accent = Some(format!("{a:06x}"));
            }
            let stripes: Vec<Hsla> = match colors {
                Some(c) => vec![c[0], c[1], c[2], c[5]].into_iter().map(crate::themes::color).collect(),
                None => Vec::new(),
            };
            palettes = palettes.child(
                v_flex()
                    .id(("palette", i))
                    .w(crate::ui::s(104.))
                    .rounded_md()
                    .overflow_hidden()
                    .border_2()
                    .border_color(if on { primary } else { border })
                    .cursor_pointer()
                    .child(
                        h_flex()
                            .h(crate::ui::s(26.))
                            .when(stripes.is_empty(), |d| d.bg(base[0]))
                            .children(stripes.into_iter().map(|c| div().flex_1().h_full().bg(c))),
                    )
                    .child(div().px_1p5().py_0p5().text_xs().truncate().child(name))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pickers.clear();
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }

        // Own colours over the palette, with a full colour picker each.
        let mut own = v_flex().gap_1();
        for (i, (role, label)) in crate::themes::ROLES.iter().enumerate() {
            let state = self.picker(role, base[i], window, cx);
            let set = current.colors.contains_key(&format!("{mode_key}.{role}"));
            own = own.child(
                h_flex()
                    .gap_3()
                    .child(ColorPicker::new(&state))
                    .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(label)))
                    .when(set, |d| d.child(div().text_xs().text_color(muted).child(tr("свой")))),
            );
        }
        let reset = own_colors(&current);
        let has_own = reset.colors.len() != current.colors.len();

        let mut accents = h_flex().gap_2().flex_wrap().items_center();
        let default = Appearance { accent: None, ..current.clone() };
        let system = Appearance { accent: Some("system".into()), ..current.clone() };
        let system_on = current.accent.as_deref() == Some("system");
        accents = accents.child(
            Button::new("accent-system").small().label(tr("Системный")).selected(system_on).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.pickers.clear();
                    apply_appearance(system.clone(), Some(window), cx)
                },
            )),
        );
        if system_on {
            accents = accents.child(match crate::sysaccent::system_accent() {
                Some(rgb) => div().size_6().rounded_full().bg(gpui_kit::rgb(rgb)).border_1().border_color(border).into_any_element(),
                None => div().text_xs().text_color(muted).child(tr("система не сообщает цвет")).into_any_element(),
            });
        }
        accents = accents.child(
            Button::new("accent-none").small().label(tr("Как в теме")).selected(current.accent.is_none()).on_click(
                cx.listener(move |this, _, window, cx| {
                    this.pickers.clear();
                    apply_appearance(default.clone(), Some(window), cx)
                }),
            ),
        );
        for (i, (name, hex)) in ACCENTS.into_iter().enumerate() {
            let color: Hsla = gpui_kit::rgb(u32::from_str_radix(hex, 16).unwrap_or(0)).into();
            let on = current.accent.as_deref() == Some(hex);
            let next = Appearance { accent: Some(hex.to_string()), ..current.clone() };
            accents = accents.child(
                div()
                    .id(("accent", i))
                    .size_6()
                    .rounded_full()
                    .bg(color)
                    .border_2()
                    .border_color(if on { fg } else { transparent_black() })
                    .cursor_pointer()
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tr(name)).build(window, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pickers.clear();
                        apply_appearance(next.clone(), Some(window), cx)
                    })),
            );
        }
        let accent_state = self.picker("accent", primary, window, cx);
        accents = accents
            .child(div().w(crate::ui::s(8.)))
            .child(ColorPicker::new(&accent_state))
            .child(div().text_xs().text_color(muted).child(tr("любой цвет")));

        let mut radii = h_flex().gap_1();
        for (i, (r, label)) in
            [(None, tr("Как в теме")), (Some(0.), tr("Без")), (Some(3.), "3"), (Some(6.), "6"), (Some(10.), "10")]
                .into_iter()
                .enumerate()
        {
            let next = Appearance { radius: r, ..current.clone() };
            radii = radii.child(
                Button::new(("radius", i))
                    .small()
                    .label(label)
                    .selected(current.radius == r)
                    .on_click(cx.listener(move |_, _, window, cx| apply_appearance(next.clone(), Some(window), cx))),
            );
        }

        self.ensure_fonts(window, cx);
        let font_row = |label: &'static str, state: &FontSelect| {
            h_flex()
                .gap_3()
                .items_center()
                .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(label)))
                .child(
                    gpui_kit::component::select::Select::new(state)
                        .small()
                        .menu_width(crate::ui::s(320.))
                        .search_placeholder(tr("Поиск шрифта"))
                        .w(crate::ui::s(260.)),
                )
        };
        let fonts_body = match &self.fonts {
            Some(f) => v_flex()
                .gap_2()
                .child(font_row("Шрифт интерфейса", &f.ui))
                .child(font_row("Моноширинный шрифт", &f.mono)),
            None => v_flex(),
        };

        let card_bg = cx.theme().sidebar;
        let card = move |title: &'static str, body: Div| {
            v_flex()
                .w_full()
                .p_4()
                .gap_3()
                .rounded_lg()
                .bg(card_bg)
                .border_1()
                .border_color(border)
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(tr(title)))
                .child(body)
        };

        let scale_card = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child({
                        let (min, max) = (crate::ui::SCALE_MIN, crate::ui::SCALE_MAX);
                        let shown = self.scale_pending.get().unwrap_or(crate::pane::ui_scale(cx));
                        let (pending, release) = (self.scale_pending.clone(), self.scale_pending.clone());
                        let view = cx.entity().downgrade();
                        crate::ui::slider(
                            "ui-scale-slider",
                            (shown - min) / (max - min),
                            crate::ui::s(260.),
                            Rc::new(move |frac, _, cx| {
                                let scale = ((min + frac * (max - min)) * 20.).round() / 20.;
                                pending.set(Some(scale));
                                let _ = view.update(cx, |_, cx| cx.notify());
                            }),
                            Some(Rc::new(move |_, cx| {
                                if let Some(scale) = release.take() {
                                    let mut mode = crate::workspace::scale_mode(cx);
                                    mode.manual = Some(scale);
                                    crate::workspace::set_scale_mode(mode, cx);
                                    cx.refresh_windows();
                                }
                            })),
                            cx,
                        )
                    })
                    .child(div().text_sm().child(format!(
                        "{}%",
                        (self.scale_pending.get().unwrap_or(crate::pane::ui_scale(cx)) * 100.).round()
                    )))
                    .child({
                        let auto_on = crate::workspace::scale_mode(cx).manual.is_none();
                        let label = format!("{} ({}%)", tr("Авто"), (crate::workspace::scale_mode(cx).auto * 100.).round());
                        Button::new("ui-scale-auto").xsmall().ghost().selected(auto_on).label(label).on_click(cx.listener(
                            |_, _, _, cx| {
                                let mut mode = crate::workspace::scale_mode(cx);
                                mode.manual = None;
                                crate::workspace::set_scale_mode(mode, cx);
                                cx.refresh_windows();
                            },
                        ))
                    }),
            )
            .child(div().text_xs().text_color(muted).child(
                tr("Масштаб меняет интерфейс: меню, панели, вкладки, предпросмотр. «Авто» подбирает его по размеру экрана. Также Ctrl+= / Ctrl+- / Ctrl+0 (авто). Размер файлов в списке — отдельно: Ctrl+колесо мыши или ползунок справа внизу."),
            ));

        let (icon_packs, preview) = {
            let general = General::get(cx);
            let current = crate::icon_theme::canonical_setting(&general.icon_pack);
            let shown = self.pack_hover.clone().unwrap_or_else(|| current.clone());
            self.ensure_pack_preview(&shown, cx);
            let preview = self.render_pack_preview(&shown, cx);
            let mut row = h_flex().gap_1().flex_wrap();
            // (stored value, label)
            let mut choices: Vec<(String, String)> = vec![("builtin".into(), tr("Встроенные").to_string())];
            if cfg!(all(unix, not(target_os = "macos"))) {
                choices.push(("system".into(), tr("Системная тема").to_string()));
                for t in crate::icon_theme::installed_themes() {
                    choices.push((format!("theme:{}", t.id), t.name));
                }
            }
            for pack in crate::icon_theme::list_packs() {
                choices.push((pack.clone(), pack));
            }
            for (i, (value, label)) in choices.into_iter().enumerate() {
                let selected = current == value;
                let hover_value = value.clone();
                let next = General { icon_pack: value, ..general.clone() };
                row = row.child(
                    div()
                        .id(("icon-pack-w", i))
                        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            if *hovered {
                                this.pack_hover = Some(hover_value.clone());
                            } else if this.pack_hover.as_ref() == Some(&hover_value) {
                                this.pack_hover = None;
                            }
                            cx.notify();
                        }))
                        .child(
                            Button::new(("icon-pack", i))
                                .small()
                                .label(label)
                                .selected(selected)
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    set_general(next.clone(), cx);
                                    crate::icons::IconCache::global(cx).update(cx, |c, cx| {
                                        c.clear_cache();
                                        cx.notify();
                                    });
                                    cx.refresh_windows();
                                })),
                        ),
                );
            }
            let list = row.child(
                Button::new("icon-pack-dir")
                    .small()
                    .ghost()
                    .label(tr("Открыть папку пакетов"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let dir = if cfg!(all(unix, not(target_os = "macos"))) {
                            crate::icon_theme::user_icons_dir()
                        } else {
                            crate::icon_theme::icons_dir()
                        };
                        this.open_folder(dir, window, cx);
                    })),
            )
            .child(
                Button::new("icon-pack-rescan")
                    .small()
                    .ghost()
                    .label(tr("Обновить список"))
                    .on_click(cx.listener(|_, _, _, cx| {
                        crate::icon_theme::rescan();
                        crate::icons::IconCache::global(cx).update(cx, |c, cx| {
                            c.clear_cache();
                            cx.notify();
                        });
                        cx.notify();
                    })),
            )
            ;
            (list, preview)
        };
        let icon_packs = v_flex().gap_2().child(icon_packs).child(preview);

        v_flex()
            .gap_4()
            .child(card(
                "Тема и палитра",
                v_flex()
                    .gap_3()
                    .child(modes)
                    .child(palettes)
                    .child(self.render_theme_files(dark, cx)),
            ))
            .child(card(
                "Цвета и скругление",
                v_flex()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(div().text_xs().text_color(muted).child(if dark {
                                tr("Свои цвета для тёмной темы")
                            } else {
                                tr("Свои цвета для светлой темы")
                            }))
                            .when(has_own, |d| {
                                d.child(Button::new("own-reset").xsmall().ghost().label(tr("Сбросить")).on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.pickers.clear();
                                        apply_appearance(reset.clone(), Some(window), cx)
                                    }),
                                ))
                            }),
                    )
                    .child(own)
                    .child(div().text_xs().text_color(muted).child(tr("Акцентный цвет")))
                    .child(accents)
                    .child(div().text_xs().text_color(muted).child(tr("Скругление углов")))
                    .child(radii),
            ))
            .child(card("Шрифты", fonts_body))
            .child(card(
                "Масштаб и набор иконок",
                v_flex()
                    .gap_3()
                    .child(scale_card)
                    .child(div().h(px(1.)).bg(border))
                    .child(div().text_xs().text_color(muted).child(tr("Набор иконок")))
                    .child(icon_packs),
            ))
    }

    /// A row of sample icons drawn with icon pack `value` (see `icon_theme::SAMPLES`).
    fn render_pack_preview(&self, value: &str, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let px_size = px(PACK_PREVIEW_PX as f32);
        let mut row = h_flex().gap_2().items_center().min_h(px_size + crate::ui::s(16.));
        if matches!(crate::icon_theme::parse_setting(value), crate::icon_theme::Mode::Builtin) {
            // The built-in pack draws its own icons: a folder and a generic file.
            return row
                .child(Icon::new(IconName::Folder).size(px_size).text_color(muted))
                .child(Icon::new(IconName::File).size(px_size).text_color(muted));
        }
        let Some(images) = self.pack_preview.get(value) else {
            return row.child(div().text_xs().text_color(muted).child("…"));
        };
        for (sample, image) in crate::icon_theme::SAMPLES.iter().zip(images) {
            row = row.child(match image {
                Some(image) => img(image.clone()).size(px_size).flex_shrink_0().into_any_element(),
                None => Icon::new(if sample.is_dir { IconName::Folder } else { IconName::File })
                    .size(px_size)
                    .text_color(border)
                    .into_any_element(),
            });
        }
        row
    }

    fn settings_card(&self, title: &'static str, body: Div, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let card = v_flex()
            .w_full()
            .p_4()
            .gap_3()
            .rounded_lg()
            .bg(theme.sidebar)
            .border_1()
            .border_color(theme.border)
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(tr(title)))
            .child(body);
        if self.found.borrow().is_some() && self.query_matches(title, None) {
            if let Some(found) = self.found.borrow_mut().as_mut() {
                found.push((self.found_tab.get(), card.into_any_element()));
            }
            return div();
        }
        card
    }

    /// While collecting search results: whether `label` or `hint` (in the
    /// interface language or in the original) contains the query.
    fn query_matches(&self, label: &'static str, hint: Option<&'static str>) -> bool {
        let q = self.found_query.borrow();
        let has = |t: &str| t.to_lowercase().contains(q.as_str());
        has(tr(label)) || has(label) || hint.is_some_and(|h| has(tr(h)) || has(h))
    }

    /// Search results: every matching option row and every card whose title
    /// matches, grouped by section, plus matching keyboard commands.
    fn render_search_results(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        *self.found_query.borrow_mut() = query.to_string();
        *self.found.borrow_mut() = Some(Vec::new());
        for tab in 0..6 {
            self.found_tab.set(tab);
            // The section's own tree is dropped: only the matches handed over count.
            let _ = match tab {
                0 => self.render_general_section(cx).into_any_element(),
                1 => self.render_appearance(window, cx).into_any_element(),
                2 => self.render_interface_section(cx).into_any_element(),
                3 => self.render_system_section(cx).into_any_element(),
                4 => self.render_preview(cx).into_any_element(),
                _ => self.render_search_section(cx).into_any_element(),
            };
        }
        let mut hits = self.found.borrow_mut().take().unwrap_or_default();
        let keys = keymap::rows(cx).iter().filter(|r| r.1.to_lowercase().contains(query)).count();
        let mut list = v_flex().w_full().gap_3();
        if hits.is_empty() && keys == 0 {
            return div().text_sm().text_color(muted).child(tr("Ничего не найдено")).into_any_element();
        }
        for tab in 0..6 {
            let items: Vec<AnyElement> = hits.extract_if(.., |(t, _)| *t == tab).map(|(_, e)| e).collect();
            if items.is_empty() {
                continue;
            }
            list = list.child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .id(("set-found-tab", tab))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .cursor_pointer()
                            .child(tr(SECTION_TITLES[tab]))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.query_input.update(cx, |i, cx| i.set_value("", window, cx));
                                this.tab = tab;
                                cx.notify();
                            })),
                    )
                    .children(items),
            );
        }
        if keys > 0 {
            let q = query.to_string();
            list = list.child(
                v_flex().gap_1().child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(tr("Горячие клавиши"))).child(
                    Button::new("set-found-keys")
                        .ghost()
                        .small()
                        .label(trf("Команд найдено: {}", &[&keys.to_string()]))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.filter.update(cx, |i, cx| i.set_value(q.clone(), window, cx));
                            this.query_input.update(cx, |i, cx| i.set_value("", window, cx));
                            this.tab = 6;
                            cx.notify();
                        })),
                ),
            );
        }
        list.into_any_element()
    }

    fn toggle_row(
        &self,
        id: &'static str,
        checked: bool,
        label: &'static str,
        hint: Option<&'static str>,
        on_toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (accent, muted) = (theme.accent, theme.muted_foreground);
        let row = h_flex()
            .id(id)
            .gap_3()
            .px_2()
            .py_1p5()
            .rounded_md()
            .items_start()
            .cursor_pointer()
            .hover(move |d| d.bg(accent))
            .child(div().pt(crate::ui::s(2.)).child(Checkbox::new(SharedString::from(format!("{id}-box"))).checked(checked)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(tr(label)))
                    .when_some(hint, |d, h| d.child(div().text_xs().text_color(muted).child(tr(h)))),
            )
            .on_click(cx.listener(move |this, _, _, cx| on_toggle(this, cx)))
            .into_any_element();
        if self.found.borrow().is_some() && self.query_matches(label, hint) {
            if let Some(found) = self.found.borrow_mut().as_mut() {
                found.push((self.found_tab.get(), row));
            }
            return div().into_any_element();
        }
        row
    }

    fn render_general_section(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let general = General::get(cx);
        let muted = cx.theme().muted_foreground;

        let mut lang_row = h_flex().gap_1().flex_wrap();
        for (i, (code, name)) in crate::i18n::LANGUAGES
            .iter()
            .map(|(c, n)| (c.to_string(), n.to_string()))
            .chain(self.langs.iter().cloned())
            .enumerate()
        {
            let selected = general.language == code;
            let next = General { language: code, ..general.clone() };
            lang_row = lang_row.child(
                Button::new(("language", i))
                    .small()
                    .label(name)
                    .selected(selected)
                    .on_click(cx.listener(move |_, _, _, cx| set_general(next.clone(), cx))),
            );
        }

        let lang_body = v_flex().gap_2().child(lang_row).child(
            h_flex()
                .gap_2()
                .child(Button::new("i18n-template").small().label(tr("Экспорт шаблона перевода")).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.look_note = Some(match crate::i18n::export_template() {
                            Ok(p) => trf("Сохранено: {}", &[&p.display()]),
                            Err(e) => trf("Не удалось сохранить: {}", &[&e]),
                        }
                        .into());
                        cx.notify();
                    },
                )))
                .child(Button::new("i18n-folder").small().ghost().label(tr("Открыть папку языков")).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.open_folder(crate::i18n::dir(), window, cx);
                    }),
                )),
        );

        let hover_on = general.ui.hover_cards;
        let hidden_on = general.show_hidden;
        let links_on = general.show_link_targets;
        let scrollbar_on = general.list_scrollbar;
        let autoscroll_on = general.middle_autoscroll;
        let smooth_on = general.smooth_zoom;
        let uri_list_on = general.clipboard_files;
        let gestures_on = general.mouse_gestures;
        let layouts_path = crate::util::config_dir().map(|d| d.join("layouts.json"));
        let date_groups_on = layouts_path
            .as_ref()
            .map(|p| crate::util::load_json_resilient::<folderfox_core::layouts::LayoutStore>(p).auto_group_downloads)
            .unwrap_or(true);
        let mut target_row = h_flex().gap_1();
        for (i, (key, label)) in
            [("tab", tr("в новой вкладке")), ("window", tr("в новом окне"))].into_iter().enumerate()
        {
            let next = General { folder_target: key.into(), ..general.clone() };
            target_row = target_row.child(
                Button::new(("folder-target", i))
                    .small()
                    .label(label)
                    .selected(general.folder_target == key)
                    .on_click(cx.listener(move |_, _, _, cx| set_general(next.clone(), cx))),
            );
        }

        let files_body = v_flex()
            .gap_1()
            .child(self.toggle_row(
                "ui-hover-cards",
                hover_on,
                "Всплывающие карточки файлов у курсора",
                Some("При наведении показывает тип, размер, дату изменения/создания и расположение."),
                move |_, cx| {
                    let mut g = General::get(cx);
                    g.ui.hover_cards = !g.ui.hover_cards;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "mouse-gestures",
                gestures_on,
                "Жесты мыши (правая кнопка)",
                None,
                move |_, cx| {
                    let mut g = General::get(cx);
                    g.mouse_gestures = !g.mouse_gestures;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(div().px_2().text_xs().text_color(muted).child(crate::gesture::describe()))
            .child(self.toggle_row(
                "show-hidden",
                hidden_on,
                "Показывать скрытые файлы (Ctrl+H)",
                None,
                move |_, cx| {
                    let mut g = General::get(cx);
                    g.show_hidden = !g.show_hidden;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "show-link-targets",
                links_on,
                "Показывать цель ссылок",
                None,
                move |_, cx| {
                    let mut g = General::get(cx);
                    g.show_link_targets = !g.show_link_targets;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "list-scrollbar",
                scrollbar_on,
                "Полоса прокрутки в списке файлов",
                None,
                move |_, cx| {
                    let mut g = General::get(cx);
                    g.list_scrollbar = !g.list_scrollbar;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "middle-autoscroll",
                autoscroll_on,
                "Автопрокрутка средней кнопкой мыши",
                None,
                move |_, cx| {
                    let mut g = General::get(cx);
                    g.middle_autoscroll = !g.middle_autoscroll;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "smooth-zoom",
                smooth_on,
                "Плавный масштаб файлов",
                None,
                move |_, cx| {
                    let mut g = General::get(cx);
                    g.smooth_zoom = !g.smooth_zoom;
                    set_general(g, cx);
                },
                cx,
            ))
            .when(cfg!(target_os = "linux"), |body| {
                body.child(self.toggle_row(
                    "clipboard-uri-list",
                    uri_list_on,
                    "Вставлять скопированные файлы как файлы",
                    Some("Как в Thunar: скопированные в буфер обмена файлы мессенджеры, браузер и другие программы вставят как файлы, а текстовые поля — как путь. Выключите, если какая-то программа вставляет file:// вместо пути."),
                    move |_, cx| {
                        let mut g = General::get(cx);
                        g.clipboard_files = !g.clipboard_files;
                        set_general(g, cx);
                    },
                    cx,
                ))
            })
            .child(self.toggle_row(
                "date-groups",
                date_groups_on,
                "Группировать «Загрузки» по дате",
                Some("Разделы «Сегодня», «Вчера», «На прошлой неделе». Выключение убирает группировку по дате во всех папках."),
                move |_, cx| {
                    if let Some(path) = layouts_path.clone() {
                        let mut store: folderfox_core::layouts::LayoutStore = crate::util::load_json_resilient(&path);
                        store.set_date_grouping(!date_groups_on);
                        let _ = crate::util::write_json_atomic(&path, &store, false);
                    }
                    crate::pane::reload_layouts(cx);
                    cx.refresh_windows();
                },
                cx,
            ))
            .child(
                v_flex()
                    .pt_2()
                    .gap_1p5()
                    .child(div().text_xs().text_color(muted).child(tr("Папки из других программ открывать")))
                    .child(target_row),
            );

        let term_body = v_flex()
            .gap_1p5()
            .child(Input::new(&self.terminal_input).small())
            .child(div().text_xs().text_color(muted).child(tr(
                "Команда запуска; {dir} заменяется папкой, без {dir} папка добавляется в конец.",
            )));

        let convert_body = self.render_convert_body(cx);
        v_flex()
            .gap_4()
            .child(self.settings_card("Язык / Language", lang_body, cx))
            .child(self.settings_card("Файлы и поведение", files_body, cx))
            .child(self.settings_card("Терминал (пусто — автоматически)", term_body, cx))
            .child(self.settings_card("Конвертация", convert_body, cx))
    }

    /// ffmpeg path and quality presets of "Convert to".
    fn render_convert_body(&mut self, cx: &mut Context<Self>) -> Div {
        use crate::convert::ConvertConfig;
        let cfg = General::get(cx).convert;
        let muted = cx.theme().muted_foreground;
        let found = crate::convert::ffmpeg_path(&cfg);
        let status = match &found {
            Some(p) => trf("ffmpeg: {}", &[&p.display()]),
            None => tr("ffmpeg не найден — аудио и видео конвертироваться не будут. Установите его (Windows: winget install Gyan.FFmpeg, Linux: пакет ffmpeg) или укажите путь.").to_string(),
        };
        fn row(
            id: &'static str,
            label: &'static str,
            options: Vec<(u32, String)>,
            current: u32,
            set: fn(&mut ConvertConfig, u32),
            cx: &mut Context<SettingsView>,
        ) -> Div {
            let mut r = h_flex().gap_1().flex_wrap().items_center().child(
                div().text_sm().w(crate::ui::s(170.)).flex_shrink_0().child(tr(label)),
            );
            for (i, (value, text)) in options.into_iter().enumerate() {
                r = r.child(
                    Button::new((id, i))
                        .small()
                        .label(text)
                        .selected(value == current)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let mut g = General::get(cx);
                            set(&mut g.convert, value);
                            set_general(g, cx);
                        })),
                );
            }
            r
        }
        v_flex()
            .gap_2()
            .child(Input::new(&self.ffmpeg_input).small())
            .child(div().text_xs().text_color(muted).child(status))
            .child(row(
                "cv-crf",
                "Качество видео",
                vec![(18, tr("Высокое").into()), (23, tr("Среднее").into()), (28, tr("Компактное").into())],
                u32::from(cfg.video_crf),
                |c, v| c.video_crf = v as u8,
                cx,
            ))
            .child(row(
                "cv-height",
                "Макс. высота видео",
                vec![(0, tr("Как в оригинале").into()), (2160, "2160p".into()), (1080, "1080p".into()), (720, "720p".into()), (480, "480p".into())],
                cfg.max_height,
                |c, v| c.max_height = v,
                cx,
            ))
            .child(row(
                "cv-abr",
                "Битрейт звука",
                [128, 192, 256, 320].into_iter().map(|k| (k, format!("{k} kbit/s"))).collect(),
                cfg.audio_kbps,
                |c, v| c.audio_kbps = v,
                cx,
            ))
            .child(row(
                "cv-gifw",
                "Ширина GIF",
                [320, 480, 640, 800].into_iter().map(|w| (w, format!("{w} px"))).collect(),
                cfg.gif_width,
                |c, v| c.gif_width = v,
                cx,
            ))
            .child(row(
                "cv-giffps",
                "Кадров в секунду GIF",
                [10, 12, 15, 24].into_iter().map(|f| (f, f.to_string())).collect(),
                cfg.gif_fps,
                |c, v| c.gif_fps = v,
                cx,
            ))
            .child(div().text_xs().text_color(muted).child(tr(
                "Документы, таблицы и изображения конвертируются встроенными библиотеками. Результат сохраняется рядом с исходником; существующие файлы не перезаписываются.",
            )))
    }

    fn render_interface_section(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let general = General::get(cx);
        let ui = general.ui.clone();
        let muted = cx.theme().muted_foreground;

        let presets_body = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("ui-preset-min")
                            .small()
                            .label(tr("Минимальный UI"))
                            .selected(ui == UiConfig::minimal())
                            .on_click(cx.listener(|_, _, _, cx| {
                                let mut g = General::get(cx);
                                g.ui = UiConfig::minimal();
                                set_general(g, cx);
                            })),
                    )
                    .child(
                        Button::new("ui-preset-std")
                            .small()
                            .label(tr("Стандартный"))
                            .selected(ui == UiConfig::standard())
                            .on_click(cx.listener(|_, _, _, cx| {
                                let mut g = General::get(cx);
                                g.ui = UiConfig::standard();
                                set_general(g, cx);
                            })),
                    )
                    .child(
                        Button::new("ui-preset-all")
                            .small()
                            .label(tr("Всё включено"))
                            .selected(ui == UiConfig::all())
                            .on_click(cx.listener(|_, _, _, cx| {
                                let mut g = General::get(cx);
                                g.ui = UiConfig::all();
                                set_general(g, cx);
                            })),
                    ),
            )
            .child(div().text_xs().text_color(muted).child(
                tr("Скрывайте любые панели, кнопки и модули — горячие клавиши и Палитра команд (Ctrl+K) продолжают работать."),
            ));

        let panels_body = v_flex()
            .gap_0p5()
            .child(self.toggle_row(
                "ui-sidebar",
                ui.show_sidebar,
                "Боковая панель (Места / Дерево)",
                None,
                |_, cx| {
                    let mut g = General::get(cx);
                    g.ui.show_sidebar = !g.ui.show_sidebar;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "ui-sb-hover",
                ui.sidebar_hover,
                "Свёрнутая панель раскрывается при наведении",
                Some("Свёрнутая панель — полоса значков мест; при наведении полная панель выезжает поверх файлов. Булавка в панели закрепляет её. Выключено — свёрнутая панель показывает инструменты."),
                |_, cx| {
                    let mut g = General::get(cx);
                    g.ui.sidebar_hover = !g.ui.sidebar_hover;
                    set_general(g, cx);
                },
                cx,
            ))
            .child({
                let style = ui.tab_style.clone();
                let mut row = h_flex().gap_2().px_2().py_1p5().items_center().child(
                    div().text_sm().w(crate::ui::s(170.)).flex_shrink_0().child(tr("Вид вкладок")),
                );
                for (i, (key, label)) in [("browser", "Как в браузере"), ("pills", "Капсулы")].into_iter().enumerate() {
                    row = row.child(
                        Button::new(("tab-style", i))
                            .small()
                            .label(tr(label))
                            .selected(style == key)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let mut g = General::get(cx);
                                g.ui.tab_style = key.into();
                                set_general(g, cx);
                            })),
                    );
                }
                row
            })
            .child(self.toggle_row(
                "ui-sb-tools",
                ui.show_sidebar_tools,
                "Панель инструментов внизу боковой панели",
                None,
                |_, cx| {
                    let mut g = General::get(cx);
                    g.ui.show_sidebar_tools = !g.ui.show_sidebar_tools;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "ui-statusbar",
                ui.show_status_bar,
                "Строка состояния снизу",
                None,
                |_, cx| {
                    let mut g = General::get(cx);
                    g.ui.show_status_bar = !g.ui.show_status_bar;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "ui-status-git",
                ui.show_status_git,
                "Индикатор ветки Git в строке состояния",
                None,
                |_, cx| {
                    let mut g = General::get(cx);
                    g.ui.show_status_git = !g.ui.show_status_git;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "show-perf",
                general.show_perf,
                "Показывать панель производительности (FPS, кадр, ОЗУ)",
                None,
                |_, cx| {
                    let mut g = General::get(cx);
                    g.show_perf = !g.show_perf;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(self.toggle_row(
                "fields-open",
                general.fields_open,
                "Поля фильтра и поиска всегда раскрыты",
                Some("Выключено — на панели значки; поле раскрывается по клику, Ctrl+F или Ctrl+E и сворачивается, когда пустое."),
                |_, cx| {
                    let mut g = General::get(cx);
                    g.fields_open = !g.fields_open;
                    set_general(g, cx);
                },
                cx,
            ));

        macro_rules! feat {
            ($id:expr, $field:ident, $label:expr) => {
                self.toggle_row(
                    $id,
                    ui.$field,
                    $label,
                    None,
                    |_, cx| {
                        let mut g = General::get(cx);
                        g.ui.$field = !g.ui.$field;
                        set_general(g, cx);
                    },
                    cx,
                )
            };
        }

        let modules_body = h_flex()
            .gap_4()
            .items_start()
            .child(
                v_flex()
                    .flex_1()
                    .gap_0p5()
                    .child(feat!("feat-git", feat_git, "Git-репозиторий"))
                    .child(feat!("feat-diskusage", feat_disk_usage, "Анализ диска (Treemap)"))
                    .child(feat!("feat-shelf", feat_shelf, "Полка (накопитель файлов)"))
                    .child(feat!("feat-tags", feat_tags, "Цветные теги"))
                    .child(feat!("feat-organizer", feat_organizer, "Автоорганизатор папки"))
                    .child(feat!("feat-clouds", feat_clouds, "Облака и FTP"))
                    .child(feat!("feat-localsend", feat_localsend, "LocalSend (LAN)"))
                    .child(feat!("feat-ftp", feat_ftp, "FTP (небезопасно)")),
            )
            .child(
                v_flex()
                    .flex_1()
                    .gap_0p5()
                    .child(feat!("feat-dupes", feat_dupes, "Поиск дубликатов"))
                    .child(feat!("feat-speedtest", feat_speedtest, "Тест скорости"))
                    .child(feat!("feat-terminal", feat_terminal, "Терминал"))
                    .child(feat!("feat-propcols", feat_propcols, "Колонки свойств"))
                    .child(feat!("feat-recycle", feat_recycle, "Корзина в боковой панели"))
                    .child(feat!("feat-quicklook", feat_quicklook, "Быстрый просмотр (DirectLook)"))
                    .when(cfg!(windows), |d| d.child(feat!("feat-wsl", feat_wsl, "Дистрибутивы WSL в боковой панели")))
                    .child(feat!("feat-convert", feat_convert, "Конвертация файлов (контекстное меню)"))
                    .child(feat!("feat-new-file", feat_new_file, "Создание файлов (контекстное меню)"))
                    .child(feat!("feat-open-location", feat_open_location, "«Расположение файла» в контекстном меню"))
                    .when(cfg!(windows), |d| {
                        d.child(feat!("feat-run-as-admin", feat_run_as_admin, "«Запуск от имени администратора» в контекстном меню"))
                            .child(feat!("feat-pin-start", feat_pin_start, "«Закрепить в меню «Пуск»» в контекстном меню"))
                    }),
            );

        v_flex()
            .gap_4()
            .child(self.settings_card("Пресеты интерфейса", presets_body, cx))
            .child(self.settings_card("Панели и элементы окна", panels_body, cx))
            .child(self.settings_card("Видимость модулей и кнопок", modules_body, cx))
    }

    fn render_system_section(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let general = General::get(cx);
        let muted = cx.theme().muted_foreground;

        let tray_body = v_flex().child(self.toggle_row(
            "keep-in-tray",
            general.keep_in_tray,
            "Фоновый режим в трее (быстрый старт)",
            Some("При закрытии окна освобождает кэши и рабочий набор ОЗУ."),
            |_, cx| {
                let mut g = General::get(cx);
                g.keep_in_tray = !g.keep_in_tray;
                set_general(g, cx);
            },
            cx,
        ));

        let win_card = if cfg!(windows) {
            let own_menu = general.own_context_menu;
            let next_own = General { own_context_menu: true, ..general.clone() };
            let next_sys = General { own_context_menu: false, ..general.clone() };
            let catch_on = general.catch_explorer;
            let open_in_on = crate::defaultfm::is_open_in_menu();
            #[cfg(windows)]
            let dlg_on = folderfox_win::dialog_reg::is_enabled();
            #[cfg(not(windows))]
            let dlg_on = false;
            let body = v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_xs().text_color(muted).child(tr("Контекстное меню (ПКМ):")))
                        .child(
                            Button::new("ctx-menu-own")
                                .small()
                                .label(tr("Меню FolderFox"))
                                .selected(own_menu)
                                .on_click(cx.listener(move |_, _, _, cx| set_general(next_own.clone(), cx))),
                        )
                        .child(
                            Button::new("ctx-menu-sys")
                                .small()
                                .label(tr("Системное Windows"))
                                .selected(!own_menu)
                                .on_click(cx.listener(move |_, _, _, cx| set_general(next_sys.clone(), cx))),
                        ),
                )
                .child(self.toggle_row(
                    "win-open-in-menu",
                    open_in_on,
                    "Пункт «Открыть в FolderFox» в ПКМ Проводника",
                    None,
                    move |this, cx| {
                        let res = crate::defaultfm::set_open_in_menu(!open_in_on);
                        this.default_note = Some(match res {
                            Ok(()) => tr("Пункт меню Проводника обновлён.").into(),
                            Err(e) => trf("Ошибка: {}", &[&e]).into(),
                        });
                        cx.notify();
                    },
                    cx,
                ))
                .child(self.toggle_row(
                    "catch-explorer",
                    catch_on,
                    "Перехватывать новые окна Проводника",
                    None,
                    |_, cx| {
                        let mut g = General::get(cx);
                        g.catch_explorer = !g.catch_explorer;
                        set_general(g, cx);
                    },
                    cx,
                ))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .pt_1()
                        .child(div().text_xs().text_color(muted).child(if dlg_on {
                            tr("Диалоги Открыть/Сохранить: FolderFox активен")
                        } else {
                            tr("Диалоги Открыть/Сохранить: стандартные Windows")
                        }))
                        .child(
                            Button::new("win-dlg-toggle")
                                .small()
                                .label(if dlg_on {
                                    tr("Отключить диалоги FolderFox")
                                } else {
                                    tr("Заменить диалоги Открыть/Сохранить")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    #[cfg(windows)]
                                    {
                                        let res = if folderfox_win::dialog_reg::is_enabled() {
                                            folderfox_win::dialog_reg::disable()
                                        } else {
                                            std::env::current_exe()
                                                .map_err(|e| e.to_string())
                                                .and_then(|exe| folderfox_win::dialog_reg::enable(&exe))
                                        };
                                        this.default_note = Some(match res {
                                            Ok(()) => tr("Настройка системных диалогов обновлена.").into(),
                                            Err(e) => trf("Ошибка: {}", &[&e]).into(),
                                        });
                                        cx.notify();
                                    }
                                    #[cfg(not(windows))]
                                    let _ = (this, cx);
                                })),
                        ),
                );
            Some(self.settings_card("Интеграция с Windows", body, cx))
        } else {
            None
        };

        let fm_body = v_flex().child(self.render_default_fm(cx));

        let mut ops_body = v_flex().gap_2();
        if cfg!(windows) {
            ops_body = ops_body.child(self.toggle_row(
                "fast-recycle",
                general.fast_recycle,
                "Быстрое удаление в корзину ($Recycle.Bin)",
                Some("Мгновенное перемещение локальных файлов напрямую в $Recycle.Bin с автооткатом на системный Shell для сети и OneDrive."),
                |_, cx| {
                    let mut g = General::get(cx);
                    g.fast_recycle = !g.fast_recycle;
                    set_general(g, cx);
                },
                cx,
            ));
        }
        ops_body = ops_body.child(self.toggle_row(
            "disk-queue",
            general.disk_queue_enabled,
            "Очередь операций по дискам",
            Some("Выстраивает параллельные копирования на один физический диск в очередь, а на разные диски запускает одновременно."),
            |_, cx| {
                let mut g = General::get(cx);
                g.disk_queue_enabled = !g.disk_queue_enabled;
                set_general(g, cx);
            },
            cx,
        ));
        if general.disk_queue_enabled {
            let mut slots = h_flex()
                .gap_1p5()
                .items_center()
                .px_2()
                .child(div().text_xs().text_color(muted).child(tr("Одновременных операций на один диск:")));
            for n in [1usize, 2, 4] {
                let next = General { disk_queue_max_per_disk: n, ..general.clone() };
                slots = slots.child(
                    Button::new(("disk-queue-max", n))
                        .xsmall()
                        .label(n.to_string())
                        .selected(general.disk_queue_max_per_disk == n)
                        .on_click(cx.listener(move |_, _, _, cx| set_general(next.clone(), cx))),
                );
            }
            ops_body = ops_body.child(slots);
        }

        let mirror_for_check = general.update_mirror.clone();
        let checking = self.update_checking;
        let update_note = self.update_note.clone().or_else(|| crate::updater::status_notice().map(SharedString::from));
        let updates_body = v_flex()
            .gap_2()
            .child(self.toggle_row(
                "auto-update",
                general.auto_update,
                "Тихие фоновые обновления (minisign)",
                Some("Проверка цифровой подписи minisign, автооткат, если новая версия не запустилась; пауза во время копирования и на лимитном интернете. Работает в Windows, для tar.gz и AppImage в доступной для записи папке."),
                |_, cx| {
                    let mut g = General::get(cx);
                    g.auto_update = !g.auto_update;
                    set_general(g, cx);
                },
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .px_2()
                    .child(div().w(crate::ui::s(340.)).child(Input::new(&self.mirror_input).small()))
                    .child(
                        Button::new("check-updates-now")
                            .small()
                            .disabled(checking)
                            .label(if checking { tr("Проверка…") } else { tr("Проверить обновления") })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.update_checking = true;
                                this.update_note = Some(tr("Проверка обновлений…").into());
                                cx.notify();
                                let mirror = mirror_for_check.clone();
                                cx.spawn(async move |this, cx| {
                                    let outcome = cx
                                        .background_spawn(async move {
                                            crate::updater::check_and_stage(&mirror, true)
                                        })
                                        .await;
                                    let _ = this.update(cx, |this, cx| {
                                        this.update_checking = false;
                                        this.update_note = Some(match outcome {
                                            crate::updater::CheckOutcome::UpToDate => {
                                                trf("Установлена актуальная версия (v{}).", &[&crate::updater::CURRENT_VERSION]).into()
                                            }
                                            crate::updater::CheckOutcome::Staged { version } => {
                                                trf("Обновление v{} загружено и проверено — применится при следующем запуске", &[&version]).into()
                                            }
                                            crate::updater::CheckOutcome::AvailableUnsigned { version, .. } => {
                                                trf("Доступна v{}, но без подписи minisign (автоустановка пропущена).", &[&version]).into()
                                            }
                                            crate::updater::CheckOutcome::Manual { version, url } => {
                                                trf("Доступна v{}. Эта установка не может обновиться сама (папка только для чтения или установка из пакета) — скачайте: {}", &[&version, &url]).into()
                                            }
                                            crate::updater::CheckOutcome::SkippedBusy => {
                                                tr("Отложено: выполняется копирование файлов.").into()
                                            }
                                            crate::updater::CheckOutcome::SkippedMetered => {
                                                tr("Отложено: лимитное подключение к интернету.").into()
                                            }
                                            crate::updater::CheckOutcome::Error(e) => {
                                                trf("Ошибка проверки обновлений: {}", &[&e]).into()
                                            }
                                        });
                                        cx.notify();
                                    });
                                })
                                .detach();
                            })),
                    ),
            )
            .when_some(update_note, |d, note| {
                d.child(div().px_2().text_xs().text_color(muted).child(note))
            });

        let tools_body = h_flex()
            .gap_2()
            .child(Button::new("open-speedtest").small().label(tr("Тест скорости диска/сети…")).on_click(
                cx.listener(|_, _, window, cx| {
                    crate::speedtest::open(window, cx);
                }),
            ))
            .child(Button::new("open-config-dir").small().ghost().label(tr("Папка конфигов")).on_click(
                cx.listener(|this, _, window, cx| {
                    this.open_folder(crate::util::config_dir(), window, cx);
                }),
            ));

        v_flex()
            .gap_4()
            .child(self.settings_card("Файловые операции и очередь дисков", ops_body, cx))
            .child(self.settings_card("Обновления (minisign)", updates_body, cx))
            .child(self.settings_card("Фоновый режим", tray_body, cx))
            .children(win_card)
            .child(self.settings_card("Файловый менеджер по умолчанию", fm_body, cx))
            .child(self.settings_card("Диагностика и конфиги", tools_body, cx))
    }

    fn render_search_section(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let general = General::get(cx);
        let muted = cx.theme().muted_foreground;
        let index = if cfg!(windows) { "Everything" } else { "locate" };
        let mut row = h_flex().gap_1().flex_wrap();
        for (i, (key, label)) in [
            ("auto", tr("Индекс, иначе fzf или обход")),
            ("folderfox", tr("Индекс FolderFox")),
            ("index", index),
            ("fzf", "fzf"),
            ("builtin", tr("Обход текущей папки")),
        ]
        .into_iter()
        .enumerate()
        {
            let next = General { search: key.into(), ..general.clone() };
            row = row.child(
                Button::new(("search-engine", i))
                    .small()
                    .label(label)
                    .selected(general.search == key)
                    .on_click(cx.listener(move |_, _, _, cx| set_general(next.clone(), cx))),
            );
        }
        let engine_body = v_flex()
            .gap_2()
            .child(row)
            .child(div().text_xs().text_color(muted).child(
                tr("«Авто»: сначала индекс FolderFox (если построен), затем Everything (Windows) или locate (Linux), иначе fzf или обход папки."),
            ));
        let idx_body = v_flex().child(self.render_index(cx));

        v_flex()
            .gap_4()
            .child(self.settings_card("Поиск по диску (Ctrl+E)", engine_body, cx))
            .child(self.settings_card("Индекс FolderFox (встроенный аналог Everything)", idx_body, cx))
    }

    /// Refreshes cached `index::status()` / `index::config()` / `mft_build::state()` asynchronously.
    fn refresh_index_state(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (st, cfg, mft) = cx
                .background_spawn(async {
                    (crate::index::status(), crate::index::config(), crate::mft_build::state())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.index_status = Some(st);
                this.index_config = Some(cfg);
                this.mft_status = Some(mft);
                cx.notify();
            });
        })
        .detach();
    }

    /// Polls the index status while a build (own or the elevated MFT one) runs.
    fn poll_index_briefly(&mut self, cx: &mut Context<Self>) {
        self._index_poll = Some(cx.spawn(async move |this, cx| {
            for _ in 0..30 {
                cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                let (st, cfg, mft) = cx
                    .background_spawn(async {
                        (crate::index::status(), crate::index::config(), crate::mft_build::state())
                    })
                    .await;
                let keep_waiting = st.building.is_some() || mft.running;
                if this
                    .update(cx, |this, cx| {
                        this.index_status = Some(st);
                        this.index_config = Some(cfg);
                        this.mft_status = Some(mft);
                        cx.notify();
                        if !keep_waiting {
                            this._index_poll = None;
                        }
                    })
                    .is_err()
                    || !keep_waiting
                {
                    break;
                }
            }
            let _ = this.update(cx, |this, _| {
                this._index_poll = None;
            });
        }));
    }

    /// "Индекс FolderFox": status, live tracking, build buttons, exclusions.
    fn render_index(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let primary = cx.theme().primary;
        let st = self.index_status.clone().unwrap_or_default();
        let cfg = self.index_config.clone().unwrap_or_default();
        let mft = self.mft_status.clone().unwrap_or_default();
        // Redraw twice a second while a build runs.
        if (st.building.is_some() || mft.running) && self._index_poll.is_none() {
            self.poll_index_briefly(cx);
        }
        let line = match (&st.building, st.records) {
            (Some(n), _) => trf("Строится… найдено путей: {}", &[&n]),
            (None, Some(n)) => trf(
                "Путей: {} · на диске {} · построен {}",
                &[&n, &crate::fs::format_size(st.bytes), &crate::fs::format_time(st.built)],
            ),
            (None, None) => tr("Индекс не построен").to_string(),
        };
        let live_line = if st.watched > 0 {
            if cfg!(windows) {
                trf("Изменения отслеживаются: дисков {}", &[&st.watched])
            } else {
                trf("Изменения отслеживаются: папок {}", &[&st.watched])
            }
        } else {
            tr("Изменения не отслеживаются").to_string()
        };
        let changed_line = (st.changed_dirs > 0).then(|| {
            trf("С момента постройки изменилось папок: {} (записей в них: {})", &[&st.changed_dirs, &st.changed_entries])
        });
        let building = st.building.is_some();
        let report = |r: Result<(), String>, window: &mut Window, cx: &mut App| {
            if let Err(e) = r {
                gpui_kit::component::WindowExt::push_notification(window, e, cx);
            }
        };
        let mut excluded = v_flex().gap_0p5();
        let has_excluded = !cfg.excluded.is_empty();
        for (i, dir) in cfg.excluded.into_iter().enumerate() {
            excluded = excluded.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_xs().child(dir.display().to_string()))
                    .child(Button::new(("index-include", i)).xsmall().ghost().label(tr("Вернуть")).on_click(
                        cx.listener(move |this, _, window, cx| {
                            report(crate::index::set_excluded(&dir, false), window, cx);
                            this.refresh_index_state(cx);
                        }),
                    )),
            );
        }

        let building = building || mft.running;

        v_flex()
            .gap_2()
            .child(div().text_xs().text_color(muted).child(line))
            .child(div().text_xs().text_color(if st.watched > 0 { primary } else { muted }).child(live_line))
            .when_some(changed_line, |d, l| d.child(div().text_xs().text_color(muted).child(l)))
            .when(st.watch_limit, |d| {
                d.child(div().text_xs().text_color(cx.theme().warning).child(tr(
                    "Достигнут лимит inotify: часть папок не отслеживается сразу, их изменения подхватываются раз в 30 минут. Лимит поднимается через sysctl fs.inotify.max_user_watches.",
                )))
            })
            .when(mft.running, |d| d.child(div().text_xs().text_color(primary).child(tr("Индекс строится через MFT…"))))
            .when_some(mft.error.clone(), |d, e| {
                d.child(div().text_xs().text_color(cx.theme().danger).child(trf("Постройка через MFT не удалась: {}", &[&e])))
            })
            .when_some(st.error, |d, e| d.child(div().text_xs().text_color(cx.theme().danger).child(e)))
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("index-build")
                            .small()
                            .label(if st.records.is_some() { tr("Обновить индекс") } else { tr("Построить индекс") })
                            .disabled(building)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                report(crate::index::rebuild_all(), window, cx);
                                this.poll_index_briefly(cx);
                            })),
                    )
                    .when(cfg!(windows), |r| {
                        r.child(
                            Button::new("index-mft")
                                .small()
                                .label(tr("Быстро через MFT (UAC)"))
                                .disabled(building)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    report(crate::mft_build::start_elevated(), window, cx);
                                    this.poll_index_briefly(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("index-reset")
                            .small()
                            .label(tr("Сбросить индекс"))
                            .disabled(building || st.records.is_none())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                report(crate::index::reset(), window, cx);
                                this.refresh_index_state(cx);
                            })),
                    ),
            )
            .child(div().text_xs().text_color(muted).child(tr(
                "Индекс лежит на диске и почти не занимает память. Пока FolderFox запущен, новые, удалённые и переименованные файлы попадают в поиск за долю секунды; то, что изменилось, пока он был закрыт, подхватывается при запуске (на Windows — из журнала NTFS). «Быстро через MFT» один раз строит индекс за секунды с правами администратора и сразу завершается. Папку можно исключить в её «Свойствах» (Alt+Enter).",
            )))
            .when(has_excluded, |d| {
                d.child(div().text_xs().text_color(muted).child(tr("Не индексируются:"))).child(excluded)
            })
    }

    fn render_preview(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = PreviewSettings::get(cx);
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let mut grid = v_flex().gap_0p5();
        for (i, (key, label, hint)) in crate::preview::KINDS.iter().enumerate() {
            let on = current.on(key);
            let mut next = current.clone();
            if on {
                next.off.insert(key.to_string());
            } else {
                next.off.remove(*key);
            }
            grid = grid.child(
                h_flex()
                    .id(("preview-kind", i))
                    .gap_3()
                    .py_1()
                    .px_2()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|d| d.bg(cx.theme().accent))
                    .child(Checkbox::new(("preview-kind-box", i)).checked(on))
                    .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(label)))
                    .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(tr(hint)))
                    .on_click(cx.listener(move |_, _, _, cx| set_preview_settings(next.clone(), cx))),
            );
        }
        let mut sizes = h_flex().gap_1();
        for (i, (mb, label)) in [(50u64, tr("50 МБ")), (300, tr("300 МБ")), (1000, tr("1 ГБ")), (0, tr("Без ограничения"))]
            .into_iter()
            .enumerate()
        {
            let next = PreviewSettings { max_mb: mb, ..current.clone() };
            sizes = sizes.child(
                Button::new(("preview-max", i))
                    .small()
                    .label(label)
                    .selected(current.max_mb == mb)
                    .on_click(cx.listener(move |_, _, _, cx| set_preview_settings(next.clone(), cx))),
            );
        }
        let system = current.office_system;
        let toggled = PreviewSettings { office_system: !system, ..current.clone() };
        let accent = cx.theme().accent;
        let option = |id: &'static str, on: bool, label: &'static str, hint: &'static str, next: PreviewSettings, cx: &mut Context<Self>| {
            h_flex()
                .id(id)
                .gap_3()
                .py_1()
                .px_2()
                .rounded_md()
                .cursor_pointer()
                .hover(move |d| d.bg(accent))
                .child(Checkbox::new(SharedString::from(format!("{id}-box"))).checked(on))
                .child(div().w(crate::ui::s(170.)).flex_shrink_0().text_sm().child(tr(label)))
                // min_w_0 lets the hint wrap instead of widening the row.
                .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(tr(hint)))
                .on_click(cx.listener(move |_, _, _, cx| set_preview_settings(next.clone(), cx)))
        };
        let c = current.clone();
        // Properties and file details fold with a chevron in the preview.
        let parts = v_flex()
            .gap_0p5()
            .child(option(
                "preview-hints",
                c.hints,
                "Подсказки",
                "«колесо — лупа» и другие строки об управлении",
                PreviewSettings { hints: !c.hints, ..c.clone() },
                cx,
            ))
            .child(option(
                "preview-archive-files",
                c.archive_files,
                "Файлы в архивах",
                "показывать как обычные: файл распаковывается во временную папку",
                PreviewSettings { archive_files: !c.archive_files, ..c.clone() },
                cx,
            ))
            .child(option(
                "preview-player",
                c.player,
                "Видеоплеер",
                "видео играет прямо в предпросмотре; нужен mpv (libmpv-2.dll рядом с FolderFox или в папке mpv, на Linux — пакет libmpv2)",
                PreviewSettings { player: !c.player, ..c.clone() },
                cx,
            ));
        v_flex()
            .gap_3()
            .child(div().text_sm().child(tr("Что показывать")))
            .child(grid)
            .child(div().h(px(1.)).bg(border))
            .child(div().text_sm().child(tr("Вокруг предпросмотра")))
            .child(parts)
            .child(div().h(px(1.)).bg(border))
            .child(div().text_sm().child(tr("Тяжёлые файлы")))
            .child(div().text_xs().text_color(muted).child(
                tr("3D, STEP, PSD, PDF, RAW и архивы больше этого размера не открываются в предпросмотре."),
            ))
            .child(sizes)
            .when(cfg!(windows), |d| {
                d.child(
                    h_flex()
                        .id("preview-office-system")
                        .gap_3()
                        .cursor_pointer()
                        .child(Checkbox::new("preview-office-system-box").checked(system))
                        .child(v_flex().flex_1().min_w_0().child(div().text_sm().child(tr("Документы через Windows"))).child(
                            div().text_xs().text_color(muted).child(
                                tr("Word, Excel, PowerPoint, письма и другие файлы показывает тот же обработчик, что и Проводник, если он установлен. Иначе — текст и таблицы FolderFox."),
                            ),
                        ))
                        .on_click(cx.listener(move |_, _, _, cx| set_preview_settings(toggled.clone(), cx))),
                )
            })
    }

    fn render_keys(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, fg, accent, primary) =
            (theme.border, theme.muted_foreground, theme.foreground, theme.accent, theme.primary);
        let query = self.filter.read(cx).value().to_lowercase();
        let rows = keymap::rows(cx);
        let capture = self.capture;

        let chip = |id: ElementId, text: String, recording: bool| {
            div()
                .id(id)
                .px_2()
                .py_0p5()
                .rounded_md()
                .border_1()
                .border_color(if recording { primary } else { border })
                .when(recording, |d| d.bg(accent))
                .text_xs()
                .text_color(if recording { fg } else { muted })
                .cursor_pointer()
                .child(text)
        };

        let mut list = v_flex().id("keymap-list").gap_0p5();
        for group in keymap::GROUPS {
            let group_rows: Vec<_> = rows
                .iter()
                .enumerate()
                .filter(|(_, r)| r.2 == group && (query.is_empty() || r.1.to_lowercase().contains(&query)))
                .collect();
            if group_rows.is_empty() {
                continue;
            }
            list = list.child(div().pt_3().pb_1().text_xs().text_color(muted).child(tr(group)));
            for (n, (id, label, _, keys, custom)) in group_rows {
                let (id, n) = (*id, n * 32);
                let mut chips = h_flex().gap_1().flex_wrap().justify_end();
                for (i, key) in keys.iter().enumerate() {
                    let recording = capture == Some(Capture { id, index: Some(i) });
                    let text = if recording { tr("Нажмите…").to_string() } else { keymap::display(key) };
                    chips = chips.child(
                        h_flex()
                            .gap_0p5()
                            .child(chip(("key", n + i).into(), text, recording).on_click(cx.listener(
                                move |this, _, _, cx| this.start_capture(id, Some(i), cx),
                            )))
                            .child(
                                Button::new(("remove", n + i))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .on_click(cx.listener(move |this, _, _, cx| this.remove_key(id, i, cx))),
                            ),
                    );
                }
                let adding = capture == Some(Capture { id, index: None });
                chips = chips.child(if adding {
                    chip(("adding", n).into(), tr("Нажмите…").to_string(), true).into_any_element()
                } else {
                    Button::new(("add", n))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Plus)
                        .on_click(cx.listener(move |this, _, _, cx| this.start_capture(id, None, cx)))
                        .into_any_element()
                });
                if *custom {
                    chips = chips.child(
                        Button::new(("reset", n))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Undo)
                            .tooltip(tr("Вернуть по умолчанию"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                keymap::reset(id, cx);
                                this.capture = None;
                                cx.notify();
                            })),
                    );
                }
                list = list.child(
                    h_flex()
                        .justify_between()
                        .gap_3()
                        .py_1()
                        .border_b_1()
                        .border_color(border)
                        .child(
                            h_flex()
                                .gap_2()
                                .text_sm()
                                .text_color(fg)
                                .child(*label)
                                .when(*custom, |d| d.child(div().text_xs().text_color(primary).child(tr("изменено")))),
                        )
                        .child(chips),
                );
            }
        }

        v_flex()
            .gap_3()
            .w_full()
            .child(Input::new(&self.filter).small())
            .children(self.message.clone().map(|m| div().text_xs().text_color(primary).child(m)))
            .child(list)
            .child(
                h_flex()
                    .justify_between()
                    .pt_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr("Клик по клавише или «+», затем нужное сочетание. Esc — отмена.")),
                    )
                    .child(Button::new("reset-all").small().label(tr("Сбросить все")).on_click(cx.listener(
                        |this, _, _, cx| {
                            keymap::reset_all(cx);
                            this.capture = None;
                            this.message = Some(tr("Все клавиши по умолчанию").into());
                            cx.notify();
                        },
                    ))),
            )
    }
}
