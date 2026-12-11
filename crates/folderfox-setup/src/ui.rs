//! The installer window: Welcome, Options, What's new, progress and result screens.
//!
//! Every size is in logical pixels multiplied by one scale factor `k`, derived
//! from the window width (itself derived from the display size), so the window
//! looks the same on 1080p and 4K. The look follows FolderFox's default dark
//! ("Carbon") palette; icons are text glyphs, nothing raster.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::text::TextView;
use gpui_kit::component::{Theme, ThemeMode, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::flow;
use crate::i18n::Lang;
use crate::options::{Env, Existing, Options};
use crate::payload;
use crate::plan;
use crate::win;

// FolderFox's Carbon palette (src/design/tokens.rs of the main crate).
const CANVAS: u32 = 0x111111;
const SURFACE: u32 = 0x1C1C1C;
const RAISED: u32 = 0x252525;
const BORDER: u32 = 0x303030;
const TEXT: u32 = 0xE7E7E7;
const MUTED: u32 = 0xA1A1AA;
const ACCENT: u32 = 0x829DE0;
const ON_ACCENT: u32 = 0x111111;
const HOVER: u32 = 0x222222;
const DANGER: u32 = 0xF08B8B;

/// Window width in design units; every size below is relative to it.
const BASE_W: f32 = 560.;

pub enum Mode {
    Install { opts: Options, existing: Option<Existing> },
    Uninstall { dir: String, all_users: bool, remove_settings: bool },
}

/// Window size from the display's logical size: width 32% of it (520..760), height 0.76 of the width.
pub fn window_size(display_w: f32) -> (f32, f32) {
    let w = (display_w * 0.32).clamp(520., 760.);
    (w, (w * 0.76).round())
}

/// The scale factor of a window width.
pub fn scale_of(width: f32) -> f32 {
    (width / BASE_W).clamp(0.9, 1.6)
}

#[derive(Clone, PartialEq)]
enum Screen {
    Welcome,
    Options,
    News,
    Confirm,
    Working,
    Done(Result<(), String>),
}

#[derive(Clone, Copy, PartialEq)]
enum Task {
    Install,
    Uninstall,
}

#[derive(Default)]
struct Shared {
    fraction: f32,
    text: String,
    cancel: bool,
    result: Option<Result<(), String>>,
}

struct Setup {
    lang: Lang,
    k: f32,
    env: Env,
    screen: Screen,
    task: Task,
    opts: Options,
    existing: Option<Existing>,
    has_mpv: bool,
    /// Screenshots: the designed window size drawn centred in a larger (compositor-made) window.
    frame: Option<(f32, f32)>,
    uninstall: Option<(String, bool)>,
    keep_settings: bool,
    folder: Entity<InputState>,
    folder_dirty: Option<String>,
    shared: Arc<Mutex<Shared>>,
    fraction: f32,
    text: String,
    _sub: Subscription,
}

pub fn run(mode: Mode) {
    gpui_kit::application().run(move |cx: &mut App| {
        gpui_kit::init(cx);
        let demo = flow::is_demo();
        // FOLDERFOX_SETUP_DISPLAY=3840x2160 simulates another display (demo builds only).
        let sim = demo
            .then(|| std::env::var("FOLDERFOX_SETUP_DISPLAY").ok())
            .flatten()
            .and_then(|v| v.split_once('x').and_then(|(w, _)| w.parse::<f32>().ok()));
        let display_w = sim
            .or_else(|| cx.primary_display().map(|d| f32::from(d.bounds().size.width)))
            .unwrap_or(1600.);
        let (w, h) = window_size(display_w);
        let k = scale_of(w);
        apply_theme(k, cx);
        let bounds = Bounds::centered(None, size(px(w), px(h)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(w), px(h))),
            is_resizable: false,
            app_id: Some("folderfox-setup".into()),
            titlebar: Some(TitlebarOptions { title: Some("FolderFox".into()), ..TitleBar::title_bar_options() }),
            window_decorations: Some(WindowDecorations::Client),
            ..TitleBar::window_options()
        };
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| {
                let mut me = Setup::new(mode, k, window, cx);
                me.frame = sim.map(|_| (w, h));
                me
            })
        });
        cx.spawn(async move |cx| {
            if opened.await.is_err() {
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}

fn apply_theme(k: f32, cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let t = Theme::global_mut(cx);
    let c = |v: u32| -> Hsla { gpui_kit::rgb(v).into() };
    t.colors.background = c(CANVAS);
    t.colors.foreground = c(TEXT);
    t.colors.border = c(BORDER);
    t.colors.input = c(BORDER);
    t.colors.caret = c(TEXT);
    t.colors.muted = c(SURFACE);
    t.colors.muted_foreground = c(MUTED);
    t.colors.accent = c(HOVER);
    t.colors.accent_foreground = c(TEXT);
    t.colors.popover = c(RAISED);
    t.colors.popover_foreground = c(TEXT);
    t.colors.primary = c(ACCENT);
    t.colors.primary_foreground = c(ON_ACCENT);
    t.colors.ring = c(ACCENT);
    t.colors.title_bar = c(CANVAS);
    t.colors.title_bar_border = c(CANVAS);
    t.colors.list = c(CANVAS);
    t.colors.list_even = c(CANVAS);
    t.colors.list_hover = c(HOVER);
    t.colors.scrollbar_thumb = c(0x57575D);
    // Components (inputs, markdown) size their text from these.
    t.font_size = px(14. * k);
    t.mono_font_size = px(12. * k);
}

fn color(v: u32) -> Hsla {
    gpui_kit::rgb(v).into()
}

impl Setup {
    fn new(mode: Mode, k: f32, window: &mut Window, cx: &mut Context<Self>) -> Setup {
        let env = Env::from_process();
        let (opts, existing, uninstall, keep) = match mode {
            Mode::Install { opts, existing } => (opts, existing, None, true),
            Mode::Uninstall { dir, all_users, remove_settings } => {
                (Options::defaults(&env), None, Some((dir, all_users)), !remove_settings)
            }
        };
        let list = payload::list(payload::embedded()).unwrap_or_default();
        let has_mpv = flow::is_demo() || plan::payload_has_mpv(&list.into_iter().map(|(n, _)| n).collect::<Vec<_>>());
        let dir = opts.dir.clone();
        let folder = cx.new(|cx| {
            let mut st = InputState::new(window, cx);
            st.set_value(dir, window, cx);
            st
        });
        let sub = cx.subscribe(&folder, |this, input, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                this.opts.dir = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        let mut me = Setup {
            lang: Lang::detect(),
            k,
            env,
            screen: if uninstall.is_some() { Screen::Confirm } else { Screen::Welcome },
            task: if uninstall.is_some() { Task::Uninstall } else { Task::Install },
            opts,
            existing,
            has_mpv,
            frame: None,
            uninstall,
            keep_settings: keep,
            folder,
            folder_dirty: None,
            shared: Arc::new(Mutex::new(Shared::default())),
            fraction: 0.,
            text: String::new(),
            _sub: sub,
        };
        if flow::is_demo() {
            me.demo_screen(cx);
        }
        me
    }

    /// Demo builds can open on a given screen (`FOLDERFOX_SETUP_SCREEN`), for screenshots.
    fn demo_screen(&mut self, cx: &mut Context<Self>) {
        let Ok(name) = std::env::var("FOLDERFOX_SETUP_SCREEN") else { return };
        match name.as_str() {
            "options" => self.screen = Screen::Options,
            "news" => self.screen = Screen::News,
            "done" => self.screen = Screen::Done(Ok(())),
            "failed" => self.screen = Screen::Done(Err("folderfox.exe: access denied".into())),
            "confirm" => {
                self.uninstall = Some((r"C:\FolderFox".into(), false));
                self.task = Task::Uninstall;
                self.screen = Screen::Confirm;
            }
            "progress" => {
                self.screen = Screen::Working;
                self.fraction = std::env::var("FOLDERFOX_SETUP_FREEZE").ok().and_then(|v| v.parse().ok()).unwrap_or(0.45);
                self.text = "folderfox-preview-worker.exe".into();
            }
            "update" => {
                self.existing = Some(Existing {
                    dir: self.opts.dir.clone(),
                    version: Some("0.12.0-dev.21".into()),
                    start_menu: true,
                    ..Default::default()
                });
            }
            _ => {}
        }
        let _ = cx;
    }

    fn u(&self, v: f32) -> Pixels {
        px(v * self.k)
    }

    fn start(&mut self, task: Task, cx: &mut Context<Self>) {
        self.task = task;
        self.screen = Screen::Working;
        self.fraction = 0.;
        self.text.clear();
        let shared = Arc::new(Mutex::new(Shared::default()));
        self.shared = shared.clone();
        let opts = self.opts.clone();
        let lang = self.lang;
        let target = self.uninstall.clone();
        let keep = self.keep_settings;
        std::thread::spawn(move || {
            let sh = shared.clone();
            let mut sink = move |f: f32, t: &str| {
                let mut g = sh.lock().unwrap_or_else(|e| e.into_inner());
                g.fraction = f;
                g.text = t.to_string();
                !g.cancel
            };
            let r = match (task, target) {
                (Task::Uninstall, Some((dir, all))) => flow::uninstall(&dir, all, !keep, false, &mut sink),
                _ => flow::install(&opts, lang, false, &mut sink),
            };
            shared.lock().unwrap_or_else(|e| e.into_inner()).result = Some(r);
        });
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(60)).await;
                let Ok(alive) = this.update(cx, |this, cx| this.poll(cx)) else { break };
                if !alive {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Copies the worker's progress; false once it is finished.
    fn poll(&mut self, cx: &mut Context<Self>) -> bool {
        let (f, t, res) = {
            let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            (g.fraction, g.text.clone(), g.result.clone())
        };
        self.fraction = f;
        if !t.is_empty() {
            self.text = t;
        }
        let done = res.is_some();
        if let Some(r) = res {
            self.screen = Screen::Done(r);
        }
        cx.notify();
        !done
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.first()
            {
                let dir = p.to_string_lossy().into_owned();
                let dir = if dir.to_lowercase().ends_with("folderfox") { dir } else { format!("{}\\FolderFox", dir.trim_end_matches(['\\', '/'])) };
                let _ = this.update(cx, |this, cx| {
                    this.opts.dir = dir.clone();
                    this.folder_dirty = Some(dir);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // ---- widgets ----

    fn button(&self, id: &'static str, label: &str, primary: bool) -> Stateful<Div> {
        let (bg, hover, fg) = if primary { (ACCENT, 0x93AAE6, ON_ACCENT) } else { (RAISED, 0x2E2E2E, TEXT) };
        div()
            .id(id)
            .h(self.u(36.))
            .px(self.u(18.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(self.u(8.))
            .bg(color(bg))
            .text_color(color(fg))
            .font_weight(if primary { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
            .text_size(self.u(14.))
            .cursor_pointer()
            .hover(move |s| s.bg(color(hover)))
            .child(label.to_string())
    }

    fn link(&self, id: &'static str, label: &str) -> Stateful<Div> {
        div()
            .id(id)
            .px(self.u(12.))
            .py(self.u(6.))
            .rounded(self.u(6.))
            .text_color(color(MUTED))
            .text_size(self.u(13.))
            .cursor_pointer()
            .hover(|s| s.bg(color(HOVER)).text_color(color(TEXT)))
            .child(label.to_string())
    }

    fn toggle(&self, id: &'static str, label: String, on: bool) -> Stateful<Div> {
        let boxed = div()
            .size(self.u(16.))
            .flex_none()
            .rounded(self.u(4.))
            .border_1()
            .border_color(color(if on { ACCENT } else { 0x57575D }))
            .bg(color(if on { ACCENT } else { CANVAS }))
            .flex()
            .items_center()
            .justify_center()
            .text_color(color(ON_ACCENT))
            .text_size(self.u(11.))
            .when(on, |d| d.child("✓"));
        h_flex()
            .id(id)
            .gap(self.u(10.))
            .py(self.u(5.))
            .items_start()
            .cursor_pointer()
            .text_size(self.u(13.))
            .child(div().pt(self.u(1.)).child(boxed))
            .child(div().flex_1().child(label))
    }

    fn segment(&self, id: &'static str, label: String, on: bool) -> Stateful<Div> {
        div()
            .id(id)
            .flex_1()
            .h(self.u(30.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(self.u(6.))
            .text_size(self.u(13.))
            .cursor_pointer()
            .bg(color(if on { 0x2B3548 } else { RAISED }))
            .text_color(color(if on { TEXT } else { MUTED }))
            .border_1()
            .border_color(color(if on { ACCENT } else { RAISED }))
            .child(label)
    }

    fn bar(&self, fraction: f32) -> Div {
        div()
            .w_full()
            .h(self.u(8.))
            .rounded(self.u(4.))
            .bg(color(RAISED))
            .child(div().h_full().rounded(self.u(4.)).bg(color(ACCENT)).w(relative(fraction.clamp(0., 1.))))
    }

    fn header(&self, title: &str, back: &'static str, cx: &mut Context<Self>) -> Div {
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .pb(self.u(12.))
            .child(div().text_size(self.u(20.)).font_weight(FontWeight::SEMIBOLD).child(title.to_string()))
            .child(self.link(back, self.lang.s().back).on_click(cx.listener(|this, _, _, cx| {
                this.screen = Screen::Welcome;
                cx.notify();
            })))
    }

    // ---- screens ----

    fn welcome(&self, cx: &mut Context<Self>) -> Div {
        let s = self.lang.s();
        let main = if self.existing.is_some() { s.update } else { s.install };
        let version = match self.existing.as_ref().and_then(|e| e.version.as_deref()) {
            Some(old) => format!("{} {} → {}", s.installed_version, old, flow::VERSION),
            None => format!("{} {}", s.version, flow::VERSION),
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(self.u(6.))
            .child(
                div()
                    .size(self.u(72.))
                    .rounded(self.u(18.))
                    .bg(color(ACCENT))
                    .text_color(color(ON_ACCENT))
                    .text_size(self.u(40.))
                    .font_weight(FontWeight::BOLD)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child("F"),
            )
            .child(div().pt(self.u(10.)).text_size(self.u(30.)).font_weight(FontWeight::BOLD).child("FolderFox"))
            .child(div().text_size(self.u(14.)).text_color(color(MUTED)).child(s.tagline))
            .child(div().pb(self.u(18.)).text_size(self.u(12.)).text_color(color(MUTED)).child(version))
            .child(
                self.button("main", main, true)
                    .w(self.u(240.))
                    .h(self.u(44.))
                    .text_size(self.u(16.))
                    .on_click(cx.listener(|this, _, _, cx| this.start(Task::Install, cx))),
            )
            .child(
                h_flex()
                    .pt(self.u(10.))
                    .gap(self.u(6.))
                    .child(self.link("opts", s.options).on_click(cx.listener(|this, _, _, cx| {
                        this.screen = Screen::Options;
                        cx.notify();
                    })))
                    .child(self.link("news", s.whats_new).on_click(cx.listener(|this, _, _, cx| {
                        this.screen = Screen::News;
                        cx.notify();
                    }))),
            )
            .when(flow::is_demo(), |d| {
                d.child(div().pt(self.u(8.)).px(self.u(24.)).text_size(self.u(11.)).text_color(color(MUTED)).child(s.demo))
            })
    }

    fn options_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        if let Some(dir) = self.folder_dirty.take() {
            self.folder.update(cx, |i, cx| i.set_value(dir, window, cx));
        }
        let s = self.lang.s();
        let admin_note = if win::is_elevated() { String::new() } else { format!(" ({})", s.needs_admin) };
        let o = self.opts.clone();
        let rows = v_flex()
            .child(self.toggle("o-start", s.start_menu.into(), o.start_menu).on_click(cx.listener(|this, _, _, cx| {
                this.opts.start_menu = !this.opts.start_menu;
                cx.notify();
            })))
            .child(self.toggle("o-desk", s.desktop.into(), o.desktop).on_click(cx.listener(|this, _, _, cx| {
                this.opts.desktop = !this.opts.desktop;
                cx.notify();
            })))
            .child(self.toggle("o-open", s.open_in.into(), o.open_in).on_click(cx.listener(|this, _, _, cx| {
                this.opts.open_in = !this.opts.open_in;
                cx.notify();
            })))
            .child(self.toggle("o-def", s.default_fm.into(), o.default_fm).on_click(cx.listener(|this, _, _, cx| {
                this.opts.default_fm = !this.opts.default_fm;
                cx.notify();
            })))
            .when(self.has_mpv, |d| {
                d.child(self.toggle("o-mpv", s.libmpv.into(), o.libmpv).on_click(cx.listener(|this, _, _, cx| {
                    this.opts.libmpv = !this.opts.libmpv;
                    cx.notify();
                })))
            });
        v_flex()
            .size_full()
            .child(self.header(s.options, "back", cx))
            .child(
                v_flex()
                    .id("options-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(self.u(10.))
                    .child(div().text_size(self.u(12.)).text_color(color(MUTED)).child(s.folder))
                    .child(
                        h_flex()
                            .gap(self.u(8.))
                            .items_center()
                            .child(div().flex_1().child(Input::new(&self.folder)))
                            .child(self.button("browse", s.browse, false).on_click(cx.listener(|this, _, _, cx| this.browse(cx)))),
                    )
                    .child(
                        h_flex()
                            .gap(self.u(8.))
                            .child(self.segment("m-me", s.for_me.into(), !o.all_users).on_click(cx.listener(|this, _, window, cx| {
                                let env = this.env.clone();
                                this.opts.set_all_users(false, &env);
                                this.folder_dirty = Some(this.opts.dir.clone());
                                window.refresh();
                                cx.notify();
                            })))
                            .child(
                                self.segment("m-all", format!("{}{admin_note}", s.for_all), o.all_users).on_click(cx.listener(
                                    |this, _, window, cx| {
                                        let env = this.env.clone();
                                        this.opts.set_all_users(true, &env);
                                        this.folder_dirty = Some(this.opts.dir.clone());
                                        window.refresh();
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .child(rows),
            )
    }

    fn news(&self, cx: &mut Context<Self>) -> Div {
        let s = self.lang.s();
        let (date, body) = notes(self.lang);
        let title = match &date {
            Some(d) => format!("{} {} · {}", s.whats_new, flow::VERSION, d),
            None => format!("{} {}", s.whats_new, flow::VERSION),
        };
        v_flex()
            .size_full()
            .child(self.header(&title, "back2", cx))
            .child(
                div()
                    .id("news-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .rounded(self.u(8.))
                    .bg(color(SURFACE))
                    .p(self.u(14.))
                    .child(match body {
                        Some(b) => TextView::markdown("notes", b).text_size(self.u(13.)).w_full().into_any_element(),
                        None => div().text_color(color(MUTED)).child(s.no_notes).into_any_element(),
                    }),
            )
            .child(div().pt(self.u(8.)).text_size(self.u(11.)).text_color(color(MUTED)).child(s.notes_link))
    }

    fn confirm(&self, cx: &mut Context<Self>) -> Div {
        let s = self.lang.s();
        let dir = self.uninstall.as_ref().map(|(d, _)| d.clone()).unwrap_or_default();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(self.u(10.))
            .child(div().text_size(self.u(24.)).font_weight(FontWeight::BOLD).child(s.uninstall_title))
            .child(div().text_size(self.u(14.)).child(s.uninstall_ask))
            .child(div().text_size(self.u(12.)).text_color(color(MUTED)).child(dir))
            .child(self.toggle("keep", s.keep_settings.into(), self.keep_settings).on_click(cx.listener(|this, _, _, cx| {
                this.keep_settings = !this.keep_settings;
                cx.notify();
            })))
            .child(
                h_flex()
                    .pt(self.u(10.))
                    .gap(self.u(10.))
                    .child(self.button("do-un", s.uninstall, true).w(self.u(150.)).on_click(cx.listener(|this, _, _, cx| {
                        this.start(Task::Uninstall, cx)
                    })))
                    .child(self.button("cancel-un", s.cancel, false).w(self.u(150.)).on_click(cx.listener(|_, _, window, _| {
                        window.remove_window();
                    }))),
            )
    }

    fn working(&self, cx: &mut Context<Self>) -> Div {
        let s = self.lang.s();
        let title = match (self.task, self.existing.is_some()) {
            (Task::Uninstall, _) => s.uninstalling,
            (_, true) => s.updating,
            _ => s.installing,
        };
        v_flex()
            .size_full()
            .justify_center()
            .gap(self.u(12.))
            .px(self.u(24.))
            .child(div().text_size(self.u(22.)).font_weight(FontWeight::SEMIBOLD).child(title))
            .child(self.bar(self.fraction))
            .child(
                h_flex()
                    .justify_between()
                    .text_size(self.u(12.))
                    .text_color(color(MUTED))
                    .child(div().child(self.text.clone()))
                    .child(div().child(format!("{}%", (self.fraction * 100.) as u32))),
            )
            .child(
                div().pt(self.u(10.)).child(self.button("cancel", s.cancel, false).on_click(cx.listener(|this, _, _, cx| {
                    this.shared.lock().unwrap_or_else(|e| e.into_inner()).cancel = true;
                    if flow::is_demo() {
                        this.screen = Screen::Done(Err(this.lang.s().cancelled.into()));
                    }
                    cx.notify();
                }))),
            )
    }

    fn done(&self, result: &Result<(), String>, cx: &mut Context<Self>) -> Div {
        let s = self.lang.s();
        let ok = result.is_ok();
        let title = match (self.task, ok, self.existing.is_some()) {
            (Task::Uninstall, true, _) => s.done_uninstall,
            (_, false, _) => s.failed,
            (_, true, true) => s.done_update,
            (_, true, false) => s.done_install,
        };
        let tint = if ok { ACCENT } else { DANGER };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(self.u(8.))
            .child(
                div()
                    .size(self.u(64.))
                    .rounded_full()
                    .border_2()
                    .border_color(color(tint))
                    .text_color(color(tint))
                    .text_size(self.u(32.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(if ok { "✓" } else { "✕" }),
            )
            .child(div().pt(self.u(6.)).text_size(self.u(22.)).font_weight(FontWeight::SEMIBOLD).child(title))
            .when_some(result.as_ref().err(), |d, e| {
                d.child(div().px(self.u(32.)).text_size(self.u(12.)).text_color(color(MUTED)).child(self.lang.explain(e)))
            })
            .child(
                h_flex()
                    .pt(self.u(14.))
                    .gap(self.u(10.))
                    .when(ok && self.task == Task::Install, |d| {
                        d.child(self.button("launch", s.launch, true).on_click(cx.listener(|this, _, window, _| {
                            win::launch(&this.opts.dir);
                            window.remove_window();
                        })))
                    })
                    .child(self.button("close", s.close, !(ok && self.task == Task::Install)).on_click(cx.listener(
                        |_, _, window, _| {
                            window.remove_window();
                        },
                    ))),
            )
    }
}

/// The release notes of this version: `(date, markdown)`. Russian when the UI is Russian
/// and a translation exists, else English.
fn notes(lang: Lang) -> (Option<String>, Option<String>) {
    const EN: &str = include_str!(concat!(env!("OUT_DIR"), "/changelog_en.md"));
    const RU: &str = include_str!(concat!(env!("OUT_DIR"), "/changelog_ru.md"));
    let raw = if lang == Lang::Ru && !RU.trim().is_empty() { RU } else { EN };
    let (date, body) = raw.split_once('\n').unwrap_or(("", ""));
    let date = (!date.trim().is_empty()).then(|| date.trim().to_string());
    let body = (!body.trim().is_empty()).then(|| body.trim().to_string());
    (date, body)
}

impl Render for Setup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let screen = self.screen.clone();
        let body = match &screen {
            Screen::Welcome => self.welcome(cx),
            Screen::Options => self.options_screen(window, cx),
            Screen::News => self.news(cx),
            Screen::Confirm => self.confirm(cx),
            Screen::Working => self.working(cx),
            Screen::Done(r) => self.done(r, cx),
        };
        let frame = self.frame;
        let inner = v_flex()
            .size_full()
            .bg(color(CANVAS))
            .text_color(color(TEXT))
            .border_1()
            .border_color(color(BORDER))
            .child(TitleBar::new().child(div().pl(self.u(4.)).text_size(self.u(12.)).text_color(color(MUTED)).child("FolderFox")))
            .child(div().flex_1().min_h_0().px(self.u(32.)).pt(self.u(8.)).pb(self.u(24.)).child(body));
        match frame {
            None => inner.into_any_element(),
            Some((w, h)) => div()
                .size_full()
                .bg(color(0x050505))
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(px(w)).h(px(h)).child(inner))
                .into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{scale_of, window_size};

    #[test]
    fn window_follows_the_display() {
        let (w, h) = window_size(1920.);
        assert!((w - 614.4).abs() < 0.01 && h == 467.0);
        assert_eq!(window_size(1000.).0, 520.);
        assert_eq!(window_size(3840.).0, 760.);
        let (w, h) = window_size(2560.);
        assert!((h / w - 0.76).abs() < 0.01);
    }

    #[test]
    fn scale_is_clamped() {
        assert_eq!(scale_of(560.), 1.0);
        assert_eq!(scale_of(520.), 0.9285714);
        assert_eq!(scale_of(760.), 760. / 560.);
        assert_eq!(scale_of(5000.), 1.6);
    }
}
