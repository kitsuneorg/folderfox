//! Small widgets of FolderFox's own.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, h_flex};
use gpui_kit::*;

// ---------------------------------------------------------------------
// UI scale. GPUI already multiplies logical pixels by the OS scale factor;
// on top of that FolderFox has its own factor (manual slider, or "auto" from
// the logical height of the display). Fonts and rems follow it through the
// theme font size; every raw pixel size must go through `s()` / `sf()`.
// ---------------------------------------------------------------------

/// Logical display height that maps to scale 1.0 in auto mode.
pub const AUTO_REF_HEIGHT: f32 = 1440.;
pub const SCALE_MIN: f32 = 0.6;
pub const SCALE_MAX: f32 = 2.0;

static SCALE_BITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3f80_0000); // 1.0

/// The effective UI scale (manual or auto), as set by `workspace::apply_ui_scale`.
pub fn scale() -> f32 {
    f32::from_bits(SCALE_BITS.load(std::sync::atomic::Ordering::Relaxed))
}

pub fn set_scale(v: f32) {
    SCALE_BITS.store(v.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

static ACTIVE_WINDOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The FolderFox window in front (0: none yet), set by each window when it
/// draws as the active one. A job started by the user belongs to it.
pub fn active_window() -> u64 {
    ACTIVE_WINDOW.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_active_window(id: u64) {
    ACTIVE_WINDOW.store(id, std::sync::atomic::Ordering::Relaxed);
}

static DPI_BITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3f80_0000);

/// The OS scale factor of the window being drawn (device px per logical
/// px), set by each window when it draws; icon and thumbnail requests
/// multiply their logical size by it to stay crisp.
pub fn dpi() -> f32 {
    f32::from_bits(DPI_BITS.load(std::sync::atomic::Ordering::Relaxed)).max(1.)
}

/// Sets both the visible tooltip and the screen-reader accessibility label
/// from one localized string so icon-only buttons always have an accessible name.
pub trait ButtonA11y {
    fn named_tooltip(self, text: impl Into<SharedString>) -> Self;
}

impl ButtonA11y for gpui_kit::component::button::Button {
    fn named_tooltip(self, text: impl Into<SharedString>) -> Self {
        let s: SharedString = text.into();
        self.accessibility_label(s.clone()).tooltip(s)
    }
}

pub fn set_dpi(v: f32) {
    if v.is_finite() && v > 0. {
        DPI_BITS.store(v.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }
}

/// A layout size of `n` design pixels at the current UI scale.
pub fn s(n: f32) -> Pixels {
    px(n * scale())
}

/// Same as `s` for plain numbers (math next to rendering).
pub fn sf(n: f32) -> f32 {
    n * scale()
}

/// Auto scale for a display of the given logical height: 1.0 up to 1440,
/// then proportional, at most 2.0, in steps of 0.05.
pub fn auto_scale_for(display_height: f32) -> f32 {
    if !display_height.is_finite() || display_height <= 0. {
        return 1.;
    }
    ((display_height / AUTO_REF_HEIGHT).clamp(1., SCALE_MAX) * 20.).round() / 20.
}

/// Auto scale of the display the window is on.
pub fn auto_scale_of(window: &Window, cx: &App) -> f32 {
    window.display(cx).map_or(1., |d| auto_scale_for(f32::from(d.bounds().size.height)))
}

#[cfg(test)]
mod scale_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn auto_scale_formula() {
        assert_eq!(auto_scale_for(1080.), 1.0);
        assert_eq!(auto_scale_for(1440.), 1.0);
        assert_eq!(auto_scale_for(2160.), 1.5);
        assert_eq!(auto_scale_for(1600.), 1.1);
        assert_eq!(auto_scale_for(5000.), 2.0);
        assert_eq!(auto_scale_for(0.), 1.0);
        assert_eq!(auto_scale_for(f32::NAN), 1.0);
    }
}

/// What a slider drag carries: the slider's id, so each slider follows only
/// its own drags.
#[derive(Clone)]
pub struct SliderDrag(SharedString);

/// Nothing follows the mouse while a slider is dragged.
struct NoPreview;

impl Render for NoPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

pub type OnSlide = Rc<dyn Fn(f32, &mut Window, &mut App)>;
pub type OnRelease = Rc<dyn Fn(&mut Window, &mut App)>;

/// A horizontal slider `width` wide at `frac` (0..1), sized in pixels so
/// the interface scale cannot pull its thumb off the track (gpui-kit's
/// thumb is in rems, its offsets in pixels). `on_slide` gets the new
/// position on press and while dragging; `on_release` runs on any release
/// of the left button over the slider or outside it (the caller knows
/// whether something is pending: the widget keeps no state between frames).
pub fn slider(
    id: &'static str,
    frac: f32,
    width: Pixels,
    on_slide: OnSlide,
    on_release: Option<OnRelease>,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let (track, fill, thumb) = (theme.border, theme.primary, theme.background);
    let frac = frac.clamp(0., 1.);
    let bounds: Rc<Cell<Bounds<Pixels>>> = Default::default();
    let cell = bounds.clone();
    let at = Rc::new(move |x: Pixels| {
        let b = bounds.get();
        let w = f32::from(b.size.width);
        if w > 0. { (f32::from(x - b.origin.x) / w).clamp(0., 1.) } else { frac }
    });
    let at_drag = at.clone();
    let (slide_down, slide_drag) = (on_slide.clone(), on_slide);
    let (release_up, release_out) = (on_release.clone(), on_release);
    const THUMB: f32 = 14.;
    const HEIGHT: f32 = 20.;
    div()
        .id(id)
        .relative()
        .w(width)
        .h(s(HEIGHT))
        .flex_shrink_0()
        .flex()
        .items_center()
        .cursor_pointer()
        .child(canvas(move |b, _, _| cell.set(b), |_, _, _, _| {}).absolute().size_full())
        .child(
            div()
                .w_full()
                .h(s(4.))
                .rounded_full()
                .bg(track)
                .child(div().h_full().rounded_full().bg(fill).w(relative(frac))),
        )
        .child(
            div()
                .absolute()
                .top(s((HEIGHT - THUMB) / 2.))
                .left(width * frac - s(THUMB / 2.))
                .size(s(THUMB))
                .rounded_full()
                .bg(thumb)
                .border_2()
                .border_color(fill),
        )
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            slide_down(at(ev.position.x), window, cx);
            cx.stop_propagation();
        })
        .on_drag(SliderDrag(id.into()), |_, _, _, cx| cx.new(|_| NoPreview))
        .on_drag_move(move |ev: &DragMoveEvent<SliderDrag>, window, cx| {
            if ev.drag(cx).0.as_ref() == id {
                slide_drag(at_drag(ev.event.position.x), window, cx);
            }
        })
        .on_mouse_up(MouseButton::Left, move |_, window, cx| {
            if let Some(f) = &release_up {
                f(window, cx);
            }
        })
        .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
            if let Some(f) = &release_out {
                f(window, cx);
            }
        })
}

/// Standard footer row for tool modals: optional left status/path text + right-aligned actions.
pub fn dialog_footer_row(
    left: Option<AnyElement>,
    actions: impl IntoIterator<Item = AnyElement>,
) -> Div {
    let mut row = h_flex().w_full().items_center().gap_2();
    if let Some(l) = left {
        row = row.child(div().flex_1().min_w_0().truncate().text_xs().child(l));
    } else {
        row = row.child(div().flex_1());
    }
    row.child(h_flex().flex_shrink_0().gap_2().items_center().children(actions))
}

/// Consistent Lucide icon-only close button for panels/modals (replaces raw `"×"` glyphs).
pub fn icon_close_btn(id: impl Into<ElementId>, tip: &'static str) -> Button {
    Button::new(id).xsmall().ghost().icon(IconName::Close).named_tooltip(tip)
}

/// Monospaced keycap badge for keyboard shortcuts (shared across Home, Palette, Settings).
pub fn kbd(text: impl Into<SharedString>, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .px_1p5()
        .py(s(1.))
        .rounded_sm()
        .border_1()
        .border_color(theme.border)
        .bg(theme.secondary)
        .font_family(theme.mono_font_family.clone())
        .text_xs()
        .text_color(theme.muted_foreground)
        .flex_shrink_0()
        .child(text.into())
}

/// Dialogs of FolderFox sit in the middle of the window over a dimmed
/// background (gpui-kit puts them a tenth from the top by default).
pub trait CenteredDialog {
    /// Its id closes exactly this dialog later, whatever opened above it.
    fn open_centered<F>(&mut self, cx: &mut App, build: F) -> gpui_kit::component::dialog::DialogId
    where
        F: Fn(gpui_kit::component::dialog::Dialog, &mut Window, &mut App) -> gpui_kit::component::dialog::Dialog + 'static;
}

impl CenteredDialog for Window {
    fn open_centered<F>(&mut self, cx: &mut App, build: F) -> gpui_kit::component::dialog::DialogId
    where
        F: Fn(gpui_kit::component::dialog::Dialog, &mut Window, &mut App) -> gpui_kit::component::dialog::Dialog + 'static,
    {
        use gpui_kit::component::WindowExt as _;
        self.open_dialog(cx, move |dialog, window, cx| build(dialog, window, cx).centered())
    }
}
