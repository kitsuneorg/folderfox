//! DirectLook (`folderfox --look <path> [--at <x>,<y>]`):
//! Isolated quick-preview process reusing FolderFox's full `Preview` engine
//! (libmpv video/audio player, PDF, Office, 3D, STEP, PSD, RAW, SVG, images,
//! highlighted code, Markdown, RAR/ISO/ZIP/7z archives, fonts, EXE).
//!
//! - Opens centered on the exact monitor where the cursor / FolderFox window is.
//! - `Esc` or `Space` closes immediately (via window-level keystroke interception).
//! - `←` / `→` steps through sibling files in the same folder.
//! - `Enter` opens with the default OS app.
//! - The window takes the size of the file and moves by its title bar; videos
//!   and music start by themselves (both switchable, Settings → Preview).

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::fs::{self, Entry};
use crate::i18n::tr;
use crate::ops;
use crate::preview::{LOOK_BAR_H, LookSize, Preview};
use crate::settings::PreviewSettings;
use crate::ui::ButtonA11y as _;

/// Height of the title bar, least size of a picture (design px).
const TITLE_H: f32 = 34.;
const MIN_W: f32 = 420.;
const MIN_H: f32 = 180.;
const LOCK_VIEW_TOOLTIP: &str = "Закрепить масштаб и позицию  L";

struct LookWindow {
    siblings: Vec<PathBuf>,
    index: usize,
    preview: Entity<Preview>,
    pinned: bool,
    lock_view: bool,
    /// When Space was pressed down inside DirectLook, for hold-to-peek on release.
    space_down_at: Option<std::time::Instant>,
    /// Name and "size · 3/12" of the file shown.
    head: (SharedString, SharedString),
    /// What the window was last sized for; a size chosen by hand stays until
    /// the next file.
    fitted: Option<LookSize>,
    focus_handle: FocusHandle,
    _subs: Vec<Subscription>,
}

impl LookWindow {
    fn new(target: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (siblings, index) = discover_siblings(&target);
        let preview = cx.new(Preview::new_quick);
        // The window is sized once the file is read.
        let loaded = cx.observe(&preview, |this, _, cx| {
            if this.fitted.is_none() {
                cx.notify();
            }
        });
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        let weak = cx.entity().downgrade();
        let key_sub = cx.intercept_keystrokes(move |ev, window, cx| {
            let ks = &ev.keystroke;
            // On macOS, Cmd+W closes the DirectLook window like any document window.
            #[cfg(target_os = "macos")]
            if ks.modifiers.platform
                && !ks.modifiers.control
                && !ks.modifiers.alt
                && !ks.modifiers.shift
                && ks.key.eq_ignore_ascii_case("w")
            {
                cx.stop_propagation();
                cx.quit();
                return;
            }
            if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
                return;
            }
            // Text typed into the search field of a big file.
            let typing = weak.read_with(cx, |this, cx| this.preview.read(cx).typing(window, cx)).unwrap_or(false);
            if typing && ks.key != "escape" {
                return;
            }
            match ks.key.as_str() {
                "escape" => {
                    cx.stop_propagation();
                    let dismissed = weak
                        .update(cx, |this, cx| {
                            this.preview.update(cx, |p, cx| p.dismiss_find(window, cx))
                        })
                        .unwrap_or(false);
                    if !dismissed {
                        cx.quit();
                    }
                }
                "space" => {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |this, _| {
                        if this.space_down_at.is_none() {
                            this.space_down_at = Some(std::time::Instant::now());
                        }
                    });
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
                "l" | "L" => {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |this, cx| this.toggle_lock_view(cx));
                }
                _ => {}
            }
        });

        let mut this = Self {
            siblings,
            index,
            preview,
            pinned: false,
            lock_view: false,
            space_down_at: None,
            head: Default::default(),
            fitted: None,
            focus_handle,
            _subs: vec![key_sub, loaded],
        };
        this.show_current(cx);
        this
    }

    fn toggle_lock_view(&mut self, cx: &mut Context<Self>) {
        self.lock_view = !self.lock_view;
        let lock_view = self.lock_view;
        self.preview.update(cx, |preview, _cx| preview.set_preserve_view_state(lock_view));
        cx.notify();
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
        self.head = item.as_ref().map_or_else(Default::default, |(_, e)| {
            let place = format!("{} / {}", self.index + 1, self.siblings.len());
            let meta = if e.is_dir { place } else { format!("{}  ·  {place}", fs::format_size(e.size)) };
            (e.name.clone().into(), meta.into())
        });
        self.fitted = None;
        let lock_view = self.lock_view;
        self.preview.update(cx, |prev, cx| {
            if lock_view {
                prev.show_preserving_zoom(item, cx);
            } else {
                prev.set_preserve_view_state(false);
                prev.show(item, cx);
            }
        });
        cx.notify();
    }

    /// Gives the window the size of the file shown, once per file.
    fn fit_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.fitted.is_some() || window.is_maximized() || window.is_fullscreen() {
            return;
        }
        let Some(want) = self.preview.read(cx).look_size() else { return };
        self.fitted = Some(want);
        if !PreviewSettings::get(cx).look_fit {
            return;
        }
        let screen = window.display(cx).map_or(size(px(1280.), px(720.)), |d| d.bounds().size);
        let k = crate::ui::scale();
        let extra = if self.preview.read(cx).quick_info { 170. * k } else { 0. };
        let (w, h) = fit(want, (screen.width.into(), screen.height.into()), TITLE_H, extra, k);
        let to = size(px(w.round()), px(h.round()));
        let now = window.viewport_size();
        if (now.width - to.width).abs() < px(2.) && (now.height - to.height).abs() < px(2.) {
            return;
        }
        // Not while drawing: the window reports its new size at once.
        window.defer(cx, move |window, cx| {
            #[cfg(windows)]
            let place = keep_center::Place::of(window);
            window.resize(to);
            #[cfg(windows)]
            if let Some(place) = place {
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                    place.restore();
                })
                .detach();
            }
            #[cfg(not(windows))]
            let _ = cx;
        });
    }
}

/// Resizing keeps the top left corner; these put the middle back.
#[cfg(windows)]
mod keep_center {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    };

    pub struct Place {
        hwnd: HWND,
        center: (i32, i32),
    }

    fn rect(hwnd: HWND) -> Option<RECT> {
        let mut r = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut r) }.ok().map(|_| r)
    }

    impl Place {
        pub fn of(window: &gpui_kit::Window) -> Option<Self> {
            let hwnd = super::hwnd(window)?;
            let r = rect(hwnd)?;
            Some(Self { hwnd, center: ((r.left + r.right) / 2, (r.top + r.bottom) / 2) })
        }

        /// Around the old middle, but inside the work area of the screen.
        pub fn restore(&self) {
            let Some(r) = rect(self.hwnd) else { return };
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let (mut x, mut y) = (self.center.0 - w / 2, self.center.1 - h / 2);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let monitor = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
            if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
                let a = info.rcWork;
                x = x.min(a.right - w).max(a.left);
                y = y.min(a.bottom - h).max(a.top);
            }
            let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = unsafe { SetWindowPos(self.hwnd, None, x, y, 0, 0, flags) };
        }
    }
}

#[cfg(windows)]
pub(crate) fn hwnd(window: &Window) -> Option<windows::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(h) = HasWindowHandle::window_handle(window).ok()?.as_raw() else { return None };
    Some(windows::Win32::Foundation::HWND(h.hwnd.get() as *mut _))
}

impl Render for LookWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::set_dpi(window.scale_factor());
        self.fit_window(window, cx);
        let theme = cx.theme();
        let (bg, fg, muted) = (theme.background, theme.foreground, theme.muted_foreground);
        let cur = self.current().cloned();
        let (name, meta) = self.head.clone();
        let (pinned, info, lock_view) = (self.pinned, self.preview.read(cx).quick_info, self.lock_view);
        let button = |id: &'static str, icon: Lucide, tip: &'static str| {
            // Occluded: the title bar around it drags the window.
            Button::new(id).small().ghost().icon(icon).named_tooltip(tip)
        };
        let show_meta = f32::from(window.viewport_size().width) / crate::ui::scale() >= 480.;
        let bar = TitleBar::new().child(
            h_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap_1()
                .items_center()
                .child(
                    h_flex()
                        .occlude()
                        .flex_shrink_0()
                        .child(button("dl-prev", Lucide::ChevronLeft, tr("Предыдущий файл")).on_click(cx.listener(
                            |this, _, _, cx| this.step(-1, cx),
                        )))
                        .child(button("dl-next", Lucide::ChevronRight, tr("Следующий файл")).on_click(cx.listener(
                            |this, _, _, cx| this.step(1, cx),
                        ))),
                )
                .child(div().flex_1().min_w_0().truncate().text_sm().child(name))
                .when(show_meta && !meta.is_empty(), |d| {
                    d.child(div().flex_shrink_0().px_1().text_xs().text_color(muted).child(meta))
                })
                .child(
                    h_flex()
                        .occlude()
                        .flex_shrink_0()
                        .child(
                            button(
                                "dl-lock",
                                if lock_view { Lucide::Lock } else { Lucide::LockOpen },
                                tr(LOCK_VIEW_TOOLTIP),
                            )
                            .selected(lock_view)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_lock_view(cx))),
                        )
                        .child(button("dl-info", Lucide::Info, tr("Свойства")).selected(info).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.preview.update(cx, |p, cx| {
                                    p.quick_info = !p.quick_info;
                                    cx.notify();
                                });
                                this.fitted = None;
                                cx.notify();
                            },
                        )))
                        .when(cfg!(windows), |d| {
                            d.child(button("dl-pin", Lucide::Pin, tr("Поверх окон")).selected(pinned).on_click(cx.listener(
                                |this, _, _window, cx| {
                                    this.pinned = !this.pinned;
                                    #[cfg(windows)]
                                    set_topmost(_window, this.pinned);
                                    cx.notify();
                                },
                            )))
                        })
                        .when_some(cur, |d, p| {
                            d.child(button("dl-open", Lucide::ExternalLink, tr("Открыть")).on_click(move |_, _, cx| {
                                let _ = ops::open(&p);
                                cx.quit();
                            }))
                        }),
                ),
        );

        v_flex()
            .id("folderfox-directlook-root")
            .track_focus(&self.focus_handle)
            .on_key_up(cx.listener(|this, ev: &KeyUpEvent, _, cx| {
                if ev.keystroke.key == "space" && this.space_down_at.take().is_some() {
                    cx.quit();
                }
            }))
            .size_full()
            .bg(bg)
            .text_color(fg)
            .child(bar)
            .child(v_flex().flex_1().min_h_0().w_full().child(self.preview.clone()))
    }
}

/// Content size of the window for `what`: the file's own size, or as large
/// as fits into `screen`. `title` is the height of the title bar, `extra` the
/// room for the details under the picture.
fn fit(what: LookSize, screen: (f32, f32), title: f32, extra: f32, scale: f32) -> (f32, f32) {
    let (max_w, max_h) = (screen.0 * 0.86, screen.1 * 0.86);
    match what {
        LookSize::Media { w, h, grow, bar } => {
            let chrome = title + extra + if bar { LOOK_BAR_H * scale } else { 0. };
            let mut k = (max_w / w).min((max_h - chrome) / h);
            if !grow {
                k = k.min(1.);
            }
            ((w * k).max(MIN_W * scale), (h * k).max(MIN_H * scale) + chrome)
        }
        LookSize::Page => ((860. * scale).min(max_w), (900. * scale).min(max_h)),
        LookSize::Card => ((460. * scale).min(max_w), (440. * scale).min(max_h)),
    }
}

fn entry_for(path: &Path) -> Entry {
    let meta = std::fs::symlink_metadata(path).ok();
    let is_link = meta.as_ref().is_some_and(|m| m.file_type().is_symlink());
    let target_meta = if is_link { std::fs::metadata(path).ok() } else { meta };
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
    // As the list sorts by name.
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    items.sort_by_cached_key(|p| name(p).to_lowercase());
    items.sort_by(|a, b| fs::natural_cmp(&name(a), &name(b)));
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
fn set_topmost(window: &Window, topmost: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };
    if let Some(hwnd) = hwnd(window) {
        let insert = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
        let _ = unsafe { SetWindowPos(hwnd, Some(insert), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE) };
    }
}

/// Entry point of `folderfox --look <path> [--at <x>,<y>]`.
pub fn run(target: PathBuf, hint_at: Option<(f32, f32)>) -> i32 {
    let title = format!("DirectLook — {}", fs::display_name(&target));
    crate::run_app(move |cx| {
        let display_id = pick_display(hint_at, cx);
        let bounds = Bounds::centered(display_id, size(px(720.), px(520.)), cx);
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
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| LookWindow::new(target, window, cx))
        });
        cx.spawn(async move |cx| {
            match opened.await {
                Ok((handle, _)) => {
                    let _ = handle.update(cx, |_, window, cx| {
                        window.activate_window();
                        cx.activate(true);
                    });
                }
                Err(e) => {
                    eprintln!("folderfox --look: cannot open the window: {e}");
                    let _ = cx.update(|cx| cx.quit());
                }
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    });
    0
}

#[cfg(test)]
mod tests {
    use super::{LOOK_BAR_H, LookSize, MIN_H, fit};

    #[test]
    fn window_takes_the_shape_of_the_file() {
        let screen = (1920., 1080.);
        let media = |w, h, grow, bar| LookSize::Media { w, h, grow, bar };
        // Portrait video: as high as fits, no bars at the sides.
        let (w, h) = fit(media(1080., 1920., false, true), screen, 34., 0., 1.);
        assert!((h - 1080. * 0.86).abs() < 1. && (w / (h - 34. - LOOK_BAR_H) - 1080. / 1920.).abs() < 0.01);
        // A small picture is not blown up, a page is.
        assert_eq!(fit(media(600., 400., false, false), screen, 34., 0., 1.), (600., 434.));
        assert!(fit(media(600., 400., true, false), screen, 34., 0., 1.).0 > 1000.);
        // Never larger than the screen, never too small for the title.
        let (w, h) = fit(media(9000., 100., false, false), screen, 34., 0., 1.);
        assert!(w <= 1920. && h >= MIN_H);
        assert!(fit(LookSize::Page, (800., 600.), 34., 0., 1.).1 <= 600.);
    }
}
