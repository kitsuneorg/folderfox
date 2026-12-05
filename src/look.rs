//! DirectLook (`folderfox --look <path> [--at <x>,<y>]`):
//! Isolated quick-preview process reusing FolderFox's full `Preview` engine
//! (libmpv video/audio player, PDF, Office, 3D, STEP, PSD, RAW, SVG, images,
//! highlighted code, Markdown, RAR/ISO/ZIP/7z archives, fonts, EXE).
//!
//! - Opens centered on the exact monitor where the cursor / FolderFox window is.
//! - `Esc` or `Space` closes immediately (via window-level keystroke interception).
//! - `←` / `→` steps through sibling files in the same folder.
//! - `Enter` opens with the default OS app.

use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::fs::{self, Entry};
use crate::i18n::tr;
use crate::ops;
use crate::preview::Preview;

struct LookWindow {
    siblings: Vec<PathBuf>,
    index: usize,
    preview: Entity<Preview>,
    pinned: bool,
    focus_handle: FocusHandle,
    _subs: Vec<Subscription>,
}

impl LookWindow {
    fn new(target: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (siblings, index) = discover_siblings(&target);
        let preview = cx.new(Preview::new);
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        let weak = cx.entity().downgrade();
        let key_sub = cx.intercept_keystrokes(move |ev, _, cx| {
            let ks = &ev.keystroke;
            if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
                return;
            }
            match ks.key.as_str() {
                "escape" | "space" => {
                    cx.stop_propagation();
                    cx.quit();
                }
                "right" => {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |this, cx| this.step(1, cx));
                }
                "left" => {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |this, cx| this.step(-1, cx));
                }
                "enter" => {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |this, cx| {
                        if let Some(p) = this.current() {
                            let _ = ops::open(p);
                            cx.quit();
                        }
                    });
                }
                _ => {}
            }
        });

        let mut this = Self {
            siblings,
            index,
            preview,
            pinned: false,
            focus_handle,
            _subs: vec![key_sub],
        };
        this.show_current(cx);
        this
    }

    fn current(&self) -> Option<&PathBuf> {
        self.siblings.get(self.index)
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.siblings.is_empty() {
            return;
        }
        let len = self.siblings.len() as isize;
        let next = ((self.index as isize + delta).rem_euclid(len)) as usize;
        if next != self.index {
            self.index = next;
            self.show_current(cx);
        }
    }

    fn show_current(&mut self, cx: &mut Context<Self>) {
        let item = self.current().map(|p| (p.clone(), entry_for(p)));
        self.preview.update(cx, |prev, cx| prev.show(item, cx));
        cx.notify();
    }
}

impl Render for LookWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, fg, muted, border) = (
            theme.background,
            theme.foreground,
            theme.muted_foreground,
            theme.border,
        );
        let cur = self.current().cloned();
        let meta_line = match &cur {
            Some(p) => {
                let sz = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                let name = fs::display_name(p);
                if p.is_dir() {
                    format!("{name} ({}/{})", self.index + 1, self.siblings.len())
                } else {
                    format!(
                        "{name} · {} ({}/{})",
                        fs::format_size(sz),
                        self.index + 1,
                        self.siblings.len()
                    )
                }
            }
            None => String::new(),
        };
        let pinned = self.pinned;

        v_flex()
            .id("folderfox-directlook-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(bg)
            .text_color(fg)
            .child(
                h_flex()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .items_center()
                    .child(
                        Button::new("dl-prev")
                            .xsmall()
                            .ghost()
                            .label("←")
                            .on_click(cx.listener(|this, _, _, cx| this.step(-1, cx))),
                    )
                    .child(
                        Button::new("dl-next")
                            .xsmall()
                            .ghost()
                            .label("→")
                            .on_click(cx.listener(|this, _, _, cx| this.step(1, cx))),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(meta_line))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Esc / Space"),
                    )
                    .child(
                        Button::new("dl-pin")
                            .xsmall()
                            .ghost()
                            .selected(pinned)
                            .label(if pinned { tr("Закреплено") } else { tr("Поверх окон") })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pinned = !this.pinned;
                                #[cfg(windows)]
                                set_topmost(this.pinned);
                                cx.notify();
                            })),
                    )
                    .when_some(cur, |d, p| {
                        d.child(
                            Button::new("dl-open")
                                .xsmall()
                                .primary()
                                .label(tr("Открыть"))
                                .on_click(move |_, _, cx| {
                                    let _ = ops::open(&p);
                                    cx.quit();
                                }),
                        )
                    })
                    .child(
                        Button::new("dl-close")
                            .xsmall()
                            .ghost()
                            .label("×")
                            .on_click(|_, _, cx| cx.quit()),
                    ),
            )
            .child(div().flex_1().min_h_0().w_full().child(self.preview.clone()))
    }
}

fn entry_for(path: &Path) -> Entry {
    let meta = std::fs::symlink_metadata(path).ok();
    let is_link = meta.as_ref().is_some_and(|m| m.file_type().is_symlink());
    let target_meta = if is_link { std::fs::metadata(path).ok() } else { meta.clone() };
    let is_dir = target_meta.as_ref().is_some_and(|m| m.is_dir());
    let size = if is_dir { 0 } else { target_meta.as_ref().map_or(0, |m| m.len()) };
    let modified = target_meta.as_ref().and_then(|m| m.modified().ok());
    let name = fs::display_name(path);
    let mut e = Entry::new(name, is_dir, false, size, modified);
    e.link = is_link;
    e
}

fn discover_siblings(target: &Path) -> (Vec<PathBuf>, usize) {
    let Some(parent) = target.parent() else {
        return (vec![target.to_path_buf()], 0);
    };
    let Ok(rd) = std::fs::read_dir(parent) else {
        return (vec![target.to_path_buf()], 0);
    };
    let mut items: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    items.sort_by(|a, b| {
        a.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .cmp(&b.file_name().map(|n| n.to_string_lossy().to_lowercase()))
    });
    if let Some(ix) = items.iter().position(|p| crate::util::path_eq(p, target)) {
        (items, ix)
    } else {
        items.insert(0, target.to_path_buf());
        (items, 0)
    }
}

/// Finds the GPUI display matching either the explicit `--at x,y` point passed
/// by the parent FolderFox window or the current OS cursor position on Windows.
fn pick_display(hint_at: Option<(f32, f32)>, cx: &App) -> Option<DisplayId> {
    let displays = cx.displays();
    if displays.is_empty() {
        return None;
    }
    if let Some((hx, hy)) = hint_at {
        let p = point(px(hx), px(hy));
        if let Some(d) = displays.iter().find(|d| d.bounds().contains(&p)) {
            return Some(d.id());
        }
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
            // Check both logical-scaled and raw physical coordinates against display bounds.
            let raw = point(px(pt.x as f32), px(pt.y as f32));
            if let Some(d) = displays.iter().find(|d| d.bounds().contains(&raw)) {
                return Some(d.id());
            }
            // Fallback: find display whose bounds center is closest to cursor.
            if let Some(d) = displays.iter().min_by(|a, b| {
                let da = dist_sq(a.bounds(), pt.x as f32, pt.y as f32);
                let db = dist_sq(b.bounds(), pt.x as f32, pt.y as f32);
                da.total_cmp(&db)
            }) {
                return Some(d.id());
            }
        }
    }
    None
}

#[cfg(windows)]
fn dist_sq(b: Bounds<Pixels>, x: f32, y: f32) -> f32 {
    let cx = f32::from(b.origin.x) + f32::from(b.size.width) * 0.5;
    let cy = f32::from(b.origin.y) + f32::from(b.size.height) * 0.5;
    (cx - x).powi(2) + (cy - y).powi(2)
}

#[cfg(windows)]
fn set_topmost(topmost: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };
    unsafe {
        let hwnd = GetForegroundWindow();
        if !hwnd.is_invalid() {
            let insert = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
            let _ = SetWindowPos(hwnd, Some(insert), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        }
    }
}

/// Entry point of `folderfox --look <path> [--at <x>,<y>]`.
pub fn run(target: PathBuf, hint_at: Option<(f32, f32)>) -> i32 {
    let title = format!("DirectLook — {}", fs::display_name(&target));
    crate::run_app(move |cx| {
        let display_id = pick_display(hint_at, cx);
        let bounds = Bounds::centered(display_id, size(px(960.), px(700.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id,
            app_id: Some("folderfox-look".into()),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                ..TitleBar::title_bar_options()
            }),
            window_decorations: Some(WindowDecorations::Client),
            ..TitleBar::window_options()
        };
        let _ = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| LookWindow::new(target, window, cx))
        });
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
    0
}
