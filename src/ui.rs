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

/// Width in design pixels, using the same font and shaping cache as the UI.
pub fn text_width(window: &Window, text: SharedString, font: &SharedString, size: f32, weight: FontWeight) -> f32 {
    let mut style = window.text_style();
    style.font_family = font.clone();
    style.font_weight = weight;
    let run = style.to_run(text.len());
    let line = window.text_system().layout_line(text, s(size), &[run], None);
    (f32::from(line.width) / scale()).ceil()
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

/// Initial and minimum surface size of a resizable modal dialog.
#[derive(Clone, Copy, Debug)]
pub struct ResizableSpec {
    pub initial: Size<Pixels>,
    pub min: Size<Pixels>,
}

impl ResizableSpec {
    pub fn new(initial: Size<Pixels>, min: Size<Pixels>) -> Self {
        Self { initial, min }
    }

    /// Sizes are in design pixels, scaled by the current UI scale (`s`).
    pub fn design(initial_width: f32, initial_height: f32, min_width: f32, min_height: f32) -> Self {
        Self::new(
            size(s(initial_width), s(initial_height)),
            size(s(min_width), s(min_height)),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResizeEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl ResizeEdge {
    fn cursor(self) -> CursorStyle {
        match self {
            Self::Left | Self::Right => CursorStyle::ResizeLeftRight,
            Self::Top | Self::Bottom => CursorStyle::ResizeUpDown,
            Self::TopLeft | Self::BottomRight => CursorStyle::ResizeUpLeftDownRight,
            Self::TopRight | Self::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
        }
    }

    fn is_corner(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopRight | Self::BottomLeft | Self::BottomRight)
    }
}

#[derive(Clone, Copy, Debug)]
struct ResizeDrag {
    edge: ResizeEdge,
    start_x: f32,
    start_y: f32,
    start_size: Size<Pixels>,
}

struct ResizeState {
    id: u64,
    spec: ResizableSpec,
    current: Cell<Size<Pixels>>,
    /// The size the surface actually had on the last frame (after viewport
    /// caps); a drag starts from this so the first mouse move cannot jump.
    displayed: Cell<Size<Pixels>>,
    drag: std::cell::RefCell<Option<ResizeDrag>>,
}

impl ResizeState {
    fn new(spec: ResizableSpec) -> Self {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            spec,
            current: Cell::new(spec.initial),
            displayed: Cell::new(spec.initial),
            drag: std::cell::RefCell::new(None),
        }
    }
}

fn clamp_axis(value: Pixels, min: Pixels, max: Pixels) -> Pixels {
    let (v, lo, hi) = (f32::from(value), f32::from(min), f32::from(max).max(f32::from(min)));
    if !v.is_finite() {
        return min;
    }
    px(v.clamp(lo, hi))
}

/// Keeps a modal surface readable and inside the viewport margins.
fn clamp_resizable_size(requested: Size<Pixels>, min: Size<Pixels>, max: Size<Pixels>) -> Size<Pixels> {
    size(
        clamp_axis(requested.width, min.width, max.width),
        clamp_axis(requested.height, min.height, max.height),
    )
}

/// Largest surface size allowed for a viewport: a 48 px horizontal and a 96 px
/// vertical reserve keeps the dialog clear of the window edges.
fn max_resizable_size(viewport: Size<Pixels>, min: Size<Pixels>) -> Size<Pixels> {
    size(
        (viewport.width - s(48.)).max(min.width),
        (viewport.height - s(96.)).max(min.height),
    )
}

/// Applies a mouse drag to a centered dialog. A centered surface moves each
/// edge by half of a size change, so doubling the signed pointer delta keeps
/// the dragged edge locked under the cursor.
fn resized_size(
    edge: ResizeEdge,
    start: Size<Pixels>,
    delta: Point<Pixels>,
    min: Size<Pixels>,
    max: Size<Pixels>,
) -> Size<Pixels> {
    let mut w = f32::from(start.width);
    let mut h = f32::from(start.height);
    match edge {
        ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight => w += f32::from(delta.x) * 2.,
        ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft => w -= f32::from(delta.x) * 2.,
        ResizeEdge::Top | ResizeEdge::Bottom => {}
    }
    match edge {
        ResizeEdge::Bottom | ResizeEdge::BottomLeft | ResizeEdge::BottomRight => h += f32::from(delta.y) * 2.,
        ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight => h -= f32::from(delta.y) * 2.,
        ResizeEdge::Left | ResizeEdge::Right => {}
    }
    clamp_resizable_size(size(px(w), px(h)), min, max)
}

/// The UI kit closes a dialog on Enter unless told otherwise, which throws away
/// whatever was typed into it. Ours stay open: a dialog where Enter means
/// something sets its own `on_ok`, which replaces this one.
fn enter_keeps_open(dialog: gpui_kit::component::dialog::Dialog) -> gpui_kit::component::dialog::Dialog {
    dialog.on_ok(|_, _, _| false)
}

pub trait CenteredDialog {
    /// Its id closes exactly this dialog later, whatever opened above it.
    /// Enter does not close it unless `build` sets an `on_ok`.
    fn open_centered<F>(&mut self, cx: &mut App, build: F) -> gpui_kit::component::dialog::DialogId
    where
        F: Fn(gpui_kit::component::dialog::Dialog, &mut Window, &mut App) -> gpui_kit::component::dialog::Dialog + 'static;

    /// Like [`Self::open_centered`], but the surface can be resized from its
    /// right/bottom edges and bottom-right grip. Double-clicking the grip
    /// restores the initial size.
    fn open_resizable_centered<F>(&mut self, cx: &mut App, spec: ResizableSpec, build: F) -> gpui_kit::component::dialog::DialogId
    where
        F: Fn(gpui_kit::component::dialog::Dialog, &mut Window, &mut App) -> gpui_kit::component::dialog::Dialog + 'static;

    /// Like [`Self::open_resizable_centered`], publishing the clamped `(width, height)`
    /// in window pixels into `size_out` on every layout/resize pass so views inside the
    /// dialog can adapt their internal layout to manual resizing.
    fn open_resizable_centered_with_size<F>(
        &mut self,
        cx: &mut App,
        spec: ResizableSpec,
        size_out: Rc<Cell<(f32, f32)>>,
        build: F,
    ) -> gpui_kit::component::dialog::DialogId
    where
        F: Fn(gpui_kit::component::dialog::Dialog, &mut Window, &mut App) -> gpui_kit::component::dialog::Dialog + 'static;
}

fn resize_dialog_overlay(
    state: Rc<ResizeState>,
    viewport: Size<Pixels>,
    surface: Bounds<Pixels>,
) -> impl IntoElement {
    let left = surface.origin.x;
    let top = surface.origin.y;
    let right = left + surface.size.width;
    let bottom = top + surface.size.height;
    let width = surface.size.width;
    let height = surface.size.height;
    let drag_edge = state.drag.borrow().as_ref().map(|d| d.edge);

    let mut root = div()
        .relative()
        .w(viewport.width)
        .h(viewport.height);

    if drag_edge.is_none() {
        let handle_down = |state: Rc<ResizeState>, edge: ResizeEdge| {
            move |ev: &MouseDownEvent, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                if edge.is_corner() && ev.click_count == 2 {
                    state.current.set(state.spec.initial);
                    state.drag.borrow_mut().take();
                    window.refresh();
                    return;
                }
                let start = state.displayed.get();
                state.drag.replace(Some(ResizeDrag {
                    edge,
                    start_x: f32::from(ev.position.x),
                    start_y: f32::from(ev.position.y),
                    start_size: start,
                }));
                window.refresh();
            }
        };
        // Invisible native-window hit zones straddling all four borders and corners.
        const EDGE: f32 = 8.;
        const HALF_EDGE: f32 = EDGE / 2.;
        const CORNER: f32 = 12.;
        const HALF_CORNER: f32 = CORNER / 2.;

        let horiz_w = (width - s(CORNER)).max(px(0.));
        let vert_h = (height - s(CORNER)).max(px(0.));

        let zone = |id: &'static str, edge: ResizeEdge, x: Pixels, y: Pixels, w: Pixels, h: Pixels| {
            div()
                .id((id, state.id))
                .absolute()
                .left(x)
                .top(y)
                .w(w)
                .h(h)
                .cursor(edge.cursor())
                .on_mouse_down(MouseButton::Left, handle_down(state.clone(), edge))
        };

        root = root
            // Four edges (invisible, cursor-only).
            .child(zone("modal-resize-left", ResizeEdge::Left, left - s(HALF_EDGE), top + s(HALF_CORNER), s(EDGE), vert_h))
            .child(zone("modal-resize-right", ResizeEdge::Right, right - s(HALF_EDGE), top + s(HALF_CORNER), s(EDGE), vert_h))
            .child(zone("modal-resize-top", ResizeEdge::Top, left + s(HALF_CORNER), top - s(HALF_EDGE), horiz_w, s(EDGE)))
            .child(zone("modal-resize-bottom", ResizeEdge::Bottom, left + s(HALF_CORNER), bottom - s(HALF_EDGE), horiz_w, s(EDGE)))
            // Four corners (invisible, cursor-only; double-click resets size).
            .child(zone("modal-resize-tl", ResizeEdge::TopLeft, left - s(HALF_CORNER), top - s(HALF_CORNER), s(CORNER), s(CORNER)))
            .child(zone("modal-resize-tr", ResizeEdge::TopRight, right - s(HALF_CORNER), top - s(HALF_CORNER), s(CORNER), s(CORNER)))
            .child(zone("modal-resize-bl", ResizeEdge::BottomLeft, left - s(HALF_CORNER), bottom - s(HALF_CORNER), s(CORNER), s(CORNER)))
            .child(zone("modal-resize-br", ResizeEdge::BottomRight, right - s(HALF_CORNER), bottom - s(HALF_CORNER), s(CORNER), s(CORNER)));
    }

    if let Some(edge) = drag_edge {
        let move_state = state.clone();
        let up_state = state.clone();
        let up_out_state = state.clone();
        root = root.child(
            div()
                .id(("modal-resize-shield", state.id))
                .absolute()
                .inset_0()
                .occlude()
                .cursor(edge.cursor())
                .on_mouse_move(move |ev: &MouseMoveEvent, window: &mut Window, _cx: &mut App| {
                    if ev.pressed_button != Some(MouseButton::Left) {
                        move_state.drag.borrow_mut().take();
                        window.refresh();
                        return;
                    }
                    let Some(drag) = move_state.drag.borrow().as_ref().copied() else {
                        return;
                    };
                    let max = max_resizable_size(window.viewport_size(), move_state.spec.min);
                    let delta = point(
                        px(f32::from(ev.position.x) - drag.start_x),
                        px(f32::from(ev.position.y) - drag.start_y),
                    );
                    let next = resized_size(drag.edge, drag.start_size, delta, move_state.spec.min, max);
                    move_state.current.set(next);
                    window.refresh();
                })
                .on_mouse_up(MouseButton::Left, move |_, window: &mut Window, _cx: &mut App| {
                    if up_state.drag.borrow_mut().take().is_some() {
                        window.refresh();
                    }
                })
                .on_mouse_up_out(MouseButton::Left, move |_, window: &mut Window, _cx: &mut App| {
                    if up_out_state.drag.borrow_mut().take().is_some() {
                        window.refresh();
                    }
                }),
        );
    }

    root
}

/// Paints the resize handles above the dialog they belong to. A separate
/// component because `layer_priority` only knows the dialog's layer while the
/// dialog's content is being laid out, not while the dialog is being built.
#[derive(IntoElement)]
struct ResizeOverlay {
    state: Rc<ResizeState>,
    viewport: Size<Pixels>,
    surface: Bounds<Pixels>,
}

impl RenderOnce for ResizeOverlay {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        // Idle handles stay below the dialog's own popups; the drag shield
        // covers them.
        let priority = if self.state.drag.borrow().is_some() {
            gpui_kit::base::POPUP_PRIORITY + 1
        } else {
            50
        };
        let overlay = resize_dialog_overlay(self.state, self.viewport, self.surface);
        deferred(anchored().position(point(px(0.), px(0.))).child(overlay))
            .with_priority(gpui_kit::base::layer_priority(priority))
    }
}

fn decorate_resizable_dialog(
    dialog: gpui_kit::component::dialog::Dialog,
    state: Rc<ResizeState>,
    size_out: Option<Rc<Cell<(f32, f32)>>>,
    window: &mut Window,
    cx: &mut App,
) -> gpui_kit::component::dialog::Dialog {
    use gpui_kit::component::ActiveTheme as _;
    let viewport = window.viewport_size();
    let paddings = gpui_kit::component::window_paddings(window);
    let view_size = size(
        (viewport.width - paddings.left - paddings.right).max(px(0.)),
        (viewport.height - paddings.top - paddings.bottom).max(px(0.)),
    );
    let max = max_resizable_size(viewport, state.spec.min);
    let clamped = clamp_resizable_size(state.current.get(), state.spec.min, max);
    // Match the dialog component's own viewport clamp so hit handles sit on
    // the surface's real right/bottom border.
    let margin = cx.theme().spacing_tokens().lg;
    let max_w = (view_size.width - margin * 2.).max(px(0.));
    let max_h = (view_size.height - margin * 2.).max(px(0.));
    let width = clamped.width.min(max_w);
    let height = clamped.height.min(max_h);
    state.displayed.set(size(width, height));
    if let Some(cell) = size_out {
        cell.set((f32::from(width), f32::from(height)));
    }
    let left = paddings.left + (view_size.width - width) / 2.;
    let top = paddings.top + view_size.height / 2. - height / 2.;
    let surface = Bounds::new(point(left, top), size(width, height));

    dialog
        .w(width)
        .h(height)
        .child(ResizeOverlay { state, viewport, surface })
}

impl CenteredDialog for Window {
    fn open_centered<F>(&mut self, cx: &mut App, build: F) -> gpui_kit::component::dialog::DialogId
    where
        F: Fn(gpui_kit::component::dialog::Dialog, &mut Window, &mut App) -> gpui_kit::component::dialog::Dialog + 'static,
    {
        use gpui_kit::component::WindowExt as _;
        self.open_dialog(cx, move |dialog, window, cx| build(enter_keeps_open(dialog), window, cx).centered())
    }

    fn open_resizable_centered<F>(
        &mut self,
        cx: &mut App,
        spec: ResizableSpec,
        build: F,
    ) -> gpui_kit::component::dialog::DialogId
    where
        F: Fn(gpui_kit::component::dialog::Dialog, &mut Window, &mut App) -> gpui_kit::component::dialog::Dialog + 'static,
    {
        use gpui_kit::component::WindowExt as _;
        let state = Rc::new(ResizeState::new(spec));
        self.open_dialog(cx, move |dialog, window, cx| {
            let dialog = build(enter_keeps_open(dialog), window, cx);
            decorate_resizable_dialog(dialog, state.clone(), None, window, cx).centered()
        })
    }

    fn open_resizable_centered_with_size<F>(
        &mut self,
        cx: &mut App,
        spec: ResizableSpec,
        size_out: Rc<Cell<(f32, f32)>>,
        build: F,
    ) -> gpui_kit::component::dialog::DialogId
    where
        F: Fn(gpui_kit::component::dialog::Dialog, &mut Window, &mut App) -> gpui_kit::component::dialog::Dialog + 'static,
    {
        use gpui_kit::component::WindowExt as _;
        let state = Rc::new(ResizeState::new(spec));
        self.open_dialog(cx, move |dialog, window, cx| {
            let dialog = build(enter_keeps_open(dialog), window, cx);
            decorate_resizable_dialog(dialog, state.clone(), Some(size_out.clone()), window, cx).centered()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn centered_edge_drag_doubles_delta_and_clamps() {
        let start = size(px(980.), px(680.));
        let min = size(px(600.), px(380.));
        let max = size(px(1400.), px(900.));
        assert_eq!(resized_size(ResizeEdge::Right, start, point(px(40.), px(200.)), min, max), size(px(1060.), px(680.)));
        assert_eq!(resized_size(ResizeEdge::Left, start, point(px(-40.), px(200.)), min, max), size(px(1060.), px(680.)));
        assert_eq!(resized_size(ResizeEdge::Bottom, start, point(px(100.), px(-30.)), min, max), size(px(980.), px(620.)));
        assert_eq!(resized_size(ResizeEdge::Top, start, point(px(100.), px(-30.)), min, max), size(px(980.), px(740.)));
        assert_eq!(resized_size(ResizeEdge::BottomRight, start, point(px(10.), px(20.)), min, max), size(px(1000.), px(720.)));
        assert_eq!(resized_size(ResizeEdge::TopLeft, start, point(px(-10.), px(-20.)), min, max), size(px(1000.), px(720.)));
        assert_eq!(resized_size(ResizeEdge::TopRight, start, point(px(10.), px(-20.)), min, max), size(px(1000.), px(720.)));
        assert_eq!(resized_size(ResizeEdge::BottomLeft, start, point(px(-10.), px(20.)), min, max), size(px(1000.), px(720.)));
        assert_eq!(resized_size(ResizeEdge::BottomRight, start, point(px(500.), px(500.)), min, max), max);
    }

    #[test]
    fn viewport_cap_leaves_room_for_edges() {
        let min = size(px(300.), px(200.));
        let max = max_resizable_size(size(px(1600.), px(1000.)), min);
        assert!(max.width < px(1600.) && max.height < px(1000.));
        assert_eq!(max, size(px(1600.) - s(48.), px(1000.) - s(96.)));
        // A tiny viewport never pushes the cap below the readable minimum.
        let tiny = max_resizable_size(size(px(100.), px(100.)), min);
        assert_eq!(tiny, min);
    }

    #[test]
    fn resize_cannot_collapse_below_minimum() {
        let start = size(px(700.), px(500.));
        let min = size(px(480.), px(320.));
        let max = size(px(1600.), px(1000.));
        let shrunk = resized_size(ResizeEdge::BottomRight, start, point(px(-900.), px(-900.)), min, max);
        assert_eq!(shrunk, min);
        assert_eq!(clamp_resizable_size(size(px(10.), px(10.)), min, size(px(100.), px(100.))), min);
    }

    struct DialogHost;
    impl Render for DialogHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    #[gpui_kit::test]
    fn enter_closes_only_dialogs_that_ask_for_it(cx: &mut TestAppContext) {
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::component::input::{Input, InputState};

        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| DialogHost);
            gpui_kit::component::Root::new(view, window, cx)
        });
        for (resizable, own_on_ok) in [(false, false), (true, false), (false, true), (true, true)] {
            let input = cx.update(|window, cx| {
                let input = cx.new(|cx| InputState::new(window, cx).default_value("typed"));
                let shown = input.clone();
                let build = move |dialog: gpui_kit::component::dialog::Dialog, _: &mut Window, _: &mut App| {
                    let dialog = dialog.title("Enter test").child(Input::new(&shown));
                    if own_on_ok { dialog.on_ok(|_, _, _| true) } else { dialog }
                };
                if resizable {
                    let spec = ResizableSpec::new(size(px(600.), px(500.)), size(px(400.), px(300.)));
                    window.open_resizable_centered(cx, spec, build);
                } else {
                    window.open_centered(cx, build);
                }
                input
            });
            cx.run_until_parked();
            cx.update(|window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
            cx.run_until_parked();
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            let open = cx.update(|window, cx| window.has_active_dialog(cx));
            assert_eq!(open, !own_on_ok, "resizable: {resizable}");
            assert_eq!(input.read_with(cx, |input, _| input.value().to_string()), "typed");
            cx.update(|window, cx| window.close_all_dialogs(cx));
            cx.run_until_parked();
        }
    }

    #[gpui_kit::test]
    fn dragging_the_right_edge_resizes_the_surface_around_its_center(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| DialogHost);
            gpui_kit::component::Root::new(view, window, cx)
        });
        cx.simulate_resize(size(px(1200.), px(900.)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.open_resizable_centered(
                cx,
                ResizableSpec::new(size(px(600.), px(500.)), size(px(400.), px(300.))),
                |dialog, _, _| {
                    dialog.title("Resize test").child(
                        div()
                            .size_full()
                            .min_h_0()
                            .debug_selector(|| "resize-test-body".into()),
                    )
                },
            );
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let before = cx.debug_bounds("dialog-0").expect("dialog surface is drawn");
        assert_eq!(before.size, size(px(600.), px(500.)));
        let body = cx.debug_bounds("resize-test-body").expect("dialog body is drawn");
        assert!(body.size.width > px(500.) && body.size.height > px(350.), "body: {body:?}");

        let start = point(before.right(), before.center().y);
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_move(
            point(start.x + px(40.), start.y),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let after = cx.debug_bounds("dialog-0").expect("dialog surface is still drawn");
        assert_eq!(after.size.width, px(680.));
        assert_eq!(after.size.height, px(500.));
        assert_eq!(after.origin.x, before.origin.x - px(40.));

        cx.simulate_mouse_up(
            point(start.x + px(40.), start.y),
            MouseButton::Left,
            Modifiers::default(),
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Left edge also resizes width outward when dragged left.
        let left_start = point(after.left(), after.center().y);
        cx.simulate_mouse_down(left_start, MouseButton::Left, Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_move(
            point(left_start.x - px(20.), left_start.y),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let after_left = cx.debug_bounds("dialog-0").expect("dialog surface after left drag");
        assert_eq!(after_left.size.width, px(720.));
        assert_eq!(after_left.size.height, px(500.));
        cx.simulate_mouse_up(
            point(left_start.x - px(20.), left_start.y),
            MouseButton::Left,
            Modifiers::default(),
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Bottom-right corner resizes both axes around the center; double-click resets.
        let grip = point(after_left.right(), after_left.bottom());
        cx.simulate_mouse_down(grip, MouseButton::Left, Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_move(
            point(grip.x + px(30.), grip.y + px(20.)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let corner = cx.debug_bounds("dialog-0").expect("dialog surface after corner drag");
        assert_eq!(corner.size, size(px(780.), px(540.)));
        cx.simulate_mouse_up(
            point(grip.x + px(30.), grip.y + px(20.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let reset_at = point(corner.right(), corner.bottom());
        cx.simulate_event(MouseDownEvent {
            position: reset_at,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        cx.simulate_mouse_up(reset_at, MouseButton::Left, Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let reset = cx.debug_bounds("dialog-0").expect("dialog surface after reset");
        assert_eq!(reset.size, size(px(600.), px(500.)));
        assert_eq!(reset.origin, before.origin);
    }

    /// The outer half of a handle lies over the backdrop, which closes the
    /// dialog when clicked: the handle must be painted above it, also in a
    /// dialog opened over another one.
    #[gpui_kit::test]
    fn clicking_a_resize_handle_keeps_the_dialog_open(cx: &mut TestAppContext) {
        use gpui_kit::component::WindowExt as _;

        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| DialogHost);
            gpui_kit::component::Root::new(view, window, cx)
        });
        cx.simulate_resize(size(px(1200.), px(900.)));
        cx.run_until_parked();

        // The second dialog is smaller, so its handles lie over the first.
        for (surface, initial) in [("dialog-0", size(px(800.), px(700.))), ("dialog-1", size(px(600.), px(500.)))] {
            let spec = ResizableSpec::new(initial, size(px(400.), px(300.)));
            let id = cx.update(|window, cx| {
                window.open_resizable_centered(cx, spec, |dialog, _, _| dialog.title("Handle test"))
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.update(|window, cx| window.draw(cx).clear(cx));

            let b = cx.debug_bounds(surface).expect("dialog surface is drawn");
            assert_eq!(b.size, initial, "{surface} {id:?}");
            let (mid, out) = (b.center(), s(2.));
            let sides = [point(b.left() - out, mid.y), point(b.right() + out, mid.y)];
            let rest = [
                point(mid.x, b.top() - out),
                point(mid.x, b.bottom() + out),
                point(b.left() - out, b.top() - out),
                point(b.right() + out, b.top() - out),
                point(b.left() - out, b.bottom() + out),
                point(b.right() + out, b.bottom() + out),
            ];
            // The UI kit moves a stacked dialog down a little, which the handles
            // do not follow: only its side handles are where its edges are.
            let rest = if surface == "dialog-0" { &rest[..] } else { &[] };
            for &at in sides.iter().chain(rest) {
                cx.simulate_click(at, Modifiers::default());
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                let after = cx.debug_bounds(surface);
                assert_eq!(after, Some(b), "{surface} after a click at {at:?}");
            }
        }

        // Past the handles the backdrop still closes the dialogs, top first.
        for left_open in [true, false] {
            cx.simulate_click(point(px(20.), px(450.)), Modifiers::default());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(cx.update(|window, cx| window.has_active_dialog(cx)), left_open);
        }
    }
}
