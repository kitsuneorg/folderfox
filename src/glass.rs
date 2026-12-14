//! Window materials: glass that lets the desktop show through, and metal.
//!
//! The material is painted once, behind everything, by the root of a main
//! window (`sync` + `layer`); panels lie on it as thin shades (`panel`,
//! `title`, `canvas`...). Theme colours stay opaque, so menus, dialogs and
//! other windows do not change. What is behind the window is unknown, so
//! `resolve` checks the text against both a white and a black desktop and
//! raises the opacity until it stays readable.

use std::sync::Arc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// The part of `appearance.json` about materials.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Glass {
    pub on: bool,
    /// A `PRESETS` key, or "custom" for the three fields at the end.
    pub preset: String,
    /// 0..1; None = the preset's own.
    pub opacity: Option<f32>,
    /// The file area keeps the theme's solid background.
    pub solid_files: bool,
    /// Own material: colour (RGB hex), blur behind the window, shine 0..1.
    pub tint: String,
    pub blur: bool,
    pub shine: f32,
}

impl Default for Glass {
    fn default() -> Self {
        Self {
            on: false,
            preset: "frosted".into(),
            opacity: None,
            solid_files: false,
            tint: "e5714a".into(),
            blur: true,
            shine: 0.4,
        }
    }
}

type Rgb3 = [f32; 3];
const WHITE: Rgb3 = [1.; 3];
const BLACK: Rgb3 = [0.; 3];

/// A gradient over the part `top..bottom` (shares of the height).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sheen {
    top: f32,
    bottom: f32,
    angle: f32,
    from: (Rgb3, f32),
    to: (Rgb3, f32),
}

fn down(top: f32, bottom: f32, from: (Rgb3, f32), to: (Rgb3, f32)) -> Sheen {
    Sheen { top, bottom, angle: 180., from, to }
}

struct Material {
    /// Colour mixed into the theme's background, and how much of it.
    tint: Rgb3,
    weight: f32,
    opacity: f32,
    behind: WindowBackgroundAppearance,
    sheens: Vec<Sheen>,
    brushed: bool,
}

/// (key, name); "mica" only where Windows has it.
pub const PRESETS: [(&str, &str); 11] = [
    ("clear", "Прозрачное"),
    ("frosted", "Матовое"),
    ("liquid", "Жидкое"),
    ("satin", "Сатин"),
    ("smoked", "Дымчатое"),
    ("amber", "Янтарь"),
    ("pearl", "Жемчуг"),
    ("obsidian", "Обсидиан"),
    ("chrome", "Хром"),
    ("aluminium", "Алюминий"),
    ("mica", "Mica"),
];

/// The presets this system can show.
pub fn presets() -> impl Iterator<Item = (&'static str, &'static str)> {
    PRESETS.into_iter().filter(|(key, _)| *key != "mica" || mica_available())
}

#[cfg(windows)]
fn mica_available() -> bool {
    static BUILD: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *BUILD.get_or_init(folderfox_win::win_extras::windows_build) >= 22621
}

#[cfg(not(windows))]
fn mica_available() -> bool {
    false
}

/// Metals cover the window: there is no opacity to choose.
pub fn is_metal(key: &str) -> bool {
    matches!(key, "chrome" | "aluminium")
}

fn material(g: &Glass, dark: bool) -> Material {
    use WindowBackgroundAppearance::{Blurred, MicaBackdrop, Opaque, Transparent};
    // Shine is white on dark glass and stronger on light glass, where white
    // hardly shows.
    let lit = |a: f32| if dark { a } else { (a * 3.).min(0.9) };
    let plain = |tint, weight, opacity, behind| Material { tint, weight, opacity, behind, sheens: Vec::new(), brushed: false };
    match g.preset.as_str() {
        "clear" => plain(WHITE, 0., 0.55, Transparent),
        "liquid" => Material {
            sheens: vec![
                down(0., 0.1, (WHITE, lit(0.16)), (WHITE, 0.)),
                down(0.9, 1., (WHITE, 0.), (WHITE, lit(0.07))),
            ],
            ..plain(WHITE, 0.03, 0.6, Blurred)
        },
        "satin" => Material {
            sheens: vec![down(0., 1., (WHITE, lit(0.06)), (BLACK, 0.06))],
            ..plain(hex3(0xFAF9F6), if dark { 0.1 } else { 0.5 }, 0.88, Blurred)
        },
        "smoked" => plain(hex3(0x141414), if dark { 0.85 } else { 0.3 }, 0.7, Blurred),
        "amber" => plain(hex3(0xE5522B), if dark { 0.2 } else { 0.22 }, 0.72, Blurred),
        "pearl" => Material {
            sheens: vec![Sheen {
                top: 0.,
                bottom: 1.,
                angle: 140.,
                from: (hex3(0xF3D9E4), if dark { 0.1 } else { 0.4 }),
                to: (hex3(0xD5EEE6), if dark { 0.08 } else { 0.4 }),
            }],
            ..plain(hex3(0xECE8F4), if dark { 0.08 } else { 0.5 }, 0.76, Blurred)
        },
        "obsidian" => Material {
            sheens: vec![Sheen {
                top: 0.,
                bottom: 1.,
                angle: 165.,
                from: (WHITE, lit(0.11)),
                to: (BLACK, if dark { 0.4 } else { 0.1 }),
            }],
            ..plain(hex3(0x0A0A0A), if dark { 0.7 } else { 0.2 }, 0.74, Blurred)
        },
        "chrome" => {
            // Polished metal, as greys of the theme: the bright sky, the horizon
            // at the toolbar, clear of the files, and the ground getting lighter.
            let grey = |v: f32| ([if dark { 0.06 + v * 0.2 } else { 0.74 + v * 0.26 }; 3], 1.);
            let stops = [(0., 1.), (0.14, 0.7), (0.17, 0.5), (0.6, 0.3), (1., 0.75)];
            Material {
                sheens: stops.windows(2).map(|w| down(w[0].0, w[1].0, grey(w[0].1), grey(w[1].1))).collect(),
                ..plain(WHITE, 0., 1., Opaque)
            }
        }
        "aluminium" => {
            let grey = |v: f32| ([if dark { 0.1 + v * 0.1 } else { 0.8 + v * 0.18 }; 3], 1.);
            Material {
                sheens: vec![down(0., 0.55, grey(1.), grey(0.5)), down(0.55, 1., grey(0.5), grey(0.8))],
                brushed: true,
                ..plain(WHITE, 0., 1., Opaque)
            }
        }
        "mica" => plain(WHITE, 0., 0.55, MicaBackdrop),
        "custom" => {
            let shine = g.shine.clamp(0., 1.);
            Material {
                sheens: vec![down(0., 0.5, (WHITE, lit(0.16) * shine), (WHITE, 0.))],
                ..plain(
                    u32::from_str_radix(&g.tint, 16).map_or(WHITE, hex3),
                    0.25,
                    0.72,
                    if g.blur { Blurred } else { Transparent },
                )
            }
        }
        // "frosted" and anything unknown.
        _ => plain(WHITE, if dark { 0.06 } else { 0.35 }, 0.75, Blurred),
    }
}

/// A material ready to be painted over the theme it was made for.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub behind: WindowBackgroundAppearance,
    /// Opacity after the check of the text; never below the one asked for.
    pub opacity: f32,
    pub solid_files: bool,
    tint: Rgb3,
    sheens: Vec<Sheen>,
    brushed: bool,
    dark: bool,
    /// Secondary text, pulled towards the main text as far as needed.
    muted: Rgb3,
}

#[derive(Default)]
struct Current(Option<Look>, Option<[Hsla; 6]>);

impl Global for Current {}

pub fn look(cx: &App) -> Option<&Look> {
    cx.try_global::<Current>().and_then(|c| c.0.as_ref())
}

fn hex3(rgb: u32) -> Rgb3 {
    [16, 8, 0].map(|s| ((rgb >> s) & 0xFF) as f32 / 255.)
}

fn rgb3(c: Hsla) -> Rgb3 {
    let c = c.to_rgb();
    [c.r, c.g, c.b]
}

fn paint(c: Rgb3, a: f32) -> Hsla {
    Rgba { r: c[0], g: c[1], b: c[2], a }.into()
}

fn mix(a: Rgb3, b: Rgb3, t: f32) -> Rgb3 {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

fn luminance(c: Rgb3) -> f32 {
    let l = c.map(|s| if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) });
    0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2]
}

fn contrast(a: Rgb3, b: Rgb3) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// White or near-black, whichever reads better on `c`; white wins a tie, as
/// on the accent colours of both desktops.
pub fn text_on(c: Hsla) -> Hsla {
    let (white, ink) = (contrast(WHITE, rgb3(c)), contrast(hex3(0x111111), rgb3(c)));
    if white >= 3. || white >= ink { paint(WHITE, 1.) } else { paint(hex3(0x111111), 1.) }
}

/// How much the sheet of the active tab is lifted off the material.
const RAISE: f32 = 0.07;

/// Every colour the text may lie on: light and dark desktop, both ends of
/// each sheen, with and without the lift of the active tab.
fn grounds(tint: Rgb3, opacity: f32, sheens: &[Sheen], strength: f32, fg: Rgb3) -> Vec<Rgb3> {
    let mut out = Vec::new();
    for desktop in [WHITE, BLACK] {
        let base = mix(desktop, tint, opacity);
        let ends = sheens.iter().flat_map(|s| [s.from, s.to]).map(|(c, a)| mix(base, c, a * strength));
        out.extend(std::iter::once(base).chain(ends));
    }
    let raised: Vec<Rgb3> = out.iter().map(|c| mix(*c, fg, RAISE)).collect();
    out.extend(raised);
    out
}

const TEXT: f32 = 4.5;
const MUTED: f32 = 3.5;

fn resolve(g: &Glass, bg: Rgb3, fg: Rgb3, muted: Rgb3, dark: bool) -> Look {
    let m = material(g, dark);
    let opaque = m.behind == WindowBackgroundAppearance::Opaque;
    let wanted = if opaque { 1. } else { g.opacity.unwrap_or(m.opacity).clamp(0.3, 1.) };
    let worst = |text: Rgb3, on: &[Rgb3]| on.iter().map(|c| contrast(text, *c)).fold(f32::MAX, f32::min);
    // First a denser glass, then a weaker effect; plain background at last.
    let mut best = (1., 0., bg);
    'found: for strength in [1., 0.8, 0.6, 0.4, 0.2] {
        let tint = mix(bg, m.tint, m.weight * strength);
        let mut opacity = wanted;
        while opacity <= wanted.max(0.9) + 0.001 {
            if worst(fg, &grounds(tint, opacity, &m.sheens, strength, fg)) >= TEXT {
                best = (opacity, strength, tint);
                break 'found;
            }
            opacity += 0.01;
        }
    }
    let (opacity, strength, tint) = best;
    let on = grounds(tint, opacity, &m.sheens, strength, fg);
    let muted = (0..=10)
        .map(|i| mix(muted, fg, i as f32 / 10.))
        .find(|c| worst(*c, &on) >= MUTED)
        .unwrap_or(fg);
    let mut sheens = m.sheens;
    for s in &mut sheens {
        s.from.1 *= strength;
        s.to.1 *= strength;
    }
    Look { behind: m.behind, opacity, solid_files: g.solid_files, tint, sheens, brushed: m.brushed, dark, muted }
}

/// Makes `g` the current material over the theme just applied. Called at the
/// end of `apply_appearance`, after the theme has got its colours.
pub fn apply(g: &Glass, cx: &mut App) {
    let look = g.on.then(|| {
        let t = cx.theme();
        resolve(g, rgb3(t.background), rgb3(t.foreground), rgb3(t.muted_foreground), t.mode.is_dark())
    });
    let base = look.as_ref().map(|_| crate::themes::base_of(cx.theme()));
    if let Some(look) = &look {
        // Lines and highlights of the theme are made for its own background;
        // here they are a share of the text colour, right on any material.
        let t = gpui_kit::component::Theme::global_mut(cx);
        let fg = t.foreground;
        t.muted_foreground = paint(look.muted, 1.);
        (t.border, t.input) = (fg.opacity(0.14), fg.opacity(0.36));
        (t.title_bar_border, t.sidebar_border, t.status_bar_border) = (t.border, t.border, t.border);
        (t.secondary, t.button, t.button_secondary) = (fg.opacity(0.07), fg.opacity(0.07), fg.opacity(0.07));
        (t.secondary_hover, t.button_hover, t.button_secondary_hover) = (fg.opacity(0.12), fg.opacity(0.12), fg.opacity(0.12));
        // Without an accent the primary colour is black or white: less is enough.
        let chosen = t.primary.opacity(if t.primary.s < 0.1 { 0.16 } else { 0.4 });
        (t.secondary_active, t.button_active, t.button_secondary_active) = (chosen, chosen, chosen);
        (t.accent, t.list_hover, t.sidebar_accent) = (fg.opacity(0.11), fg.opacity(0.08), fg.opacity(0.11));
    }
    cx.set_global(Current(look, base));
}

/// The theme's base colours without the changes made for the material.
pub fn base_of(cx: &App) -> [Hsla; 6] {
    cx.try_global::<Current>().and_then(|c| c.1).unwrap_or_else(|| crate::themes::base_of(cx.theme()))
}

/// What lies behind a main window opened now.
pub fn behind(cx: &App) -> WindowBackgroundAppearance {
    look(cx).map_or(WindowBackgroundAppearance::Opaque, |l| l.behind)
}

/// Brings the window in line with the material. `seen` is what the window
/// was last set to; cheap when nothing has changed.
pub fn sync(seen: &mut Option<(bool, WindowBackgroundAppearance)>, window: &mut Window, cx: &mut App) {
    let now = (look(cx).is_some(), behind(cx));
    if *seen == Some(now) {
        return;
    }
    let before = seen.replace(now);
    #[cfg(windows)]
    if before.is_some_and(|b| matches!(b.1, WindowBackgroundAppearance::MicaBackdrop | WindowBackgroundAppearance::Blurred))
        && let Some(hwnd) = crate::look::hwnd(window)
    {
        // gpui only ever switches this material on.
        folderfox_win::win_extras::clear_backdrop(hwnd.0 as isize);
    }
    #[cfg(not(windows))]
    let _ = before;
    window.set_background_appearance(now.1);
    #[cfg(windows)]
    if now.1 == WindowBackgroundAppearance::Blurred
        && let Some(hwnd) = crate::look::hwnd(window)
    {
        // Prefer modern DWM Acrylic on Win11 22H2+ (smooth resize/drag); on Win11 21H2
        // pause legacy SetWindowCompositionAttribute Acrylic during move/resize.
        if !folderfox_win::win_extras::apply_acrylic_backdrop(hwnd.0 as isize) {
            folderfox_win::win_extras::install_legacy_acrylic_resize_pause(hwnd.0 as isize);
        }
    }
    // The library's root paints the theme background under the window; the
    // material takes its place.
    window.defer(cx, move |window, cx| {
        if let Some(Some(root)) = window.root::<gpui_kit::component::Root>() {
            root.update(cx, |root, cx| {
                root.style().background = now.0.then(|| transparent_black().into());
                cx.notify();
            });
        }
    });
}

/// The material itself: the first child of a main window's root.
pub fn layer(window: &Window, cx: &App) -> Option<Div> {
    let look = look(cx)?;
    let r = gpui_kit::component::window_corner_radii(window, cx);
    let whole = || {
        div()
            .absolute()
            .inset_0()
            .rounded_tl(r.top_left)
            .rounded_tr(r.top_right)
            .rounded_bl(r.bottom_left)
            .rounded_br(r.bottom_right)
    };
    Some(whole().overflow_hidden().child(picture(look, look.opacity, window.viewport_size(), &whole)))
}

/// Tint, reflections and a lit upper edge, each the shape of `whole`.
fn picture(look: &Look, opacity: f32, area: Size<Pixels>, whole: &dyn Fn() -> Div) -> Div {
    let sheens = look.sheens.iter().map(|s| {
        let part = if s.top == 0. && s.bottom == 1. {
            whole()
        } else {
            let corners = whole();
            let part = div().absolute().left_0().right_0().top(relative(s.top)).h(relative(s.bottom - s.top));
            // Only the outer parts touch the window's corners.
            match (s.top == 0., s.bottom == 1.) {
                (true, _) => copy_corners(part, corners, true),
                (_, true) => copy_corners(part, corners, false),
                _ => part,
            }
        };
        part.bg(linear_gradient(
            s.angle,
            linear_color_stop(paint(s.from.0, s.from.1), 0.),
            linear_color_stop(paint(s.to.0, s.to.1), 1.),
        ))
    });
    let edge = if look.dark { 0.1 } else { 0.6 };
    whole()
        .child(whole().bg(paint(look.tint, opacity)))
        .children(sheens)
        .when(look.brushed, |d| {
            d.child(whole().overflow_hidden().children(strokes(look.dark, area)))
        })
        .child(whole().border_t_1().border_color(white().opacity(edge)))
}

fn copy_corners(mut part: Div, mut from: Div, top: bool) -> Div {
    let c = from.style().corner_radii.clone();
    let to = &mut part.style().corner_radii;
    if top {
        (to.top_left, to.top_right) = (c.top_left, c.top_right);
    } else {
        (to.bottom_left, to.bottom_right) = (c.bottom_left, c.bottom_right);
    }
    part
}

/// One tile of the brushing, in pixels of the layout.
const TILE: (u32, u32) = (1024, 512);

/// Brushed metal: fine strokes along the window, each one pixel high. Laid
/// in tiles at their own size, since stretched strokes turn into broad bands.
fn strokes(dark: bool, area: Size<Pixels>) -> impl Iterator<Item = Img> {
    let image = brushing(dark);
    let count = |len: Pixels, tile: u32| (f32::from(len) / tile as f32).ceil().max(1.) as u32;
    let (across, down) = (count(area.width, TILE.0), count(area.height, TILE.1));
    (0..across * down).map(move |i| {
        img(ImageSource::Render(image.clone()))
            .absolute()
            .left(px((i % across * TILE.0) as f32))
            .top(px((i / across * TILE.1) as f32))
            .w(px(TILE.0 as f32))
            .h(px(TILE.1 as f32))
    })
}

fn brushing(dark: bool) -> Arc<RenderImage> {
    static IMAGES: [std::sync::OnceLock<Arc<RenderImage>>; 2] = [const { std::sync::OnceLock::new() }; 2];
    IMAGES[usize::from(dark)]
        .get_or_init(|| {
            let mut seed = 0x2545_F491_u32;
            let mut noise = || {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed >> 8) as f32 / (1 << 23) as f32 - 1.
            };
            let width = TILE.0 as usize;
            // Noise averaged along the row, around its end, so tiles join.
            let mut smear = |len: usize| -> Vec<f32> {
                let raw: Vec<f32> = (0..width).map(|_| noise()).collect();
                let mut sum: f32 = raw[..len].iter().sum();
                (0..width)
                    .map(|x| {
                        let v = sum / (len as f32).sqrt();
                        sum += raw[(x + len) % width] - raw[x];
                        v
                    })
                    .collect()
            };
            let strength = if dark { 4.5 } else { 5.5 };
            let mut tile = image::RgbaImage::new(TILE.0, TILE.1);
            for y in 0..TILE.1 {
                let (long, short) = (smear(320), smear(60));
                for x in 0..width {
                    let v = (long[x] * 0.8 + short[x] * 0.4) * strength;
                    let grey = if v < 0. { 0 } else { 255 };
                    tile.put_pixel(x as u32, y, image::Rgba([grey, grey, grey, v.abs().min(14.).round() as u8]));
                }
            }
            Arc::new(RenderImage::new(vec![image::Frame::new(tile)]))
        })
        .clone()
}

/// A shade that strengthens the contrast: darker on dark, lighter on light.
fn shade(look: &Look, a: f32) -> Hsla {
    if look.dark { black().opacity(a) } else { white().opacity(a * 1.6) }
}

/// Background of the window's main area.
pub fn canvas(cx: &App) -> Hsla {
    if look(cx).is_some() { transparent_black() } else { cx.theme().background }
}

/// Background of the file area: solid on glass when asked for.
pub fn files(cx: &App) -> Hsla {
    match look(cx) {
        Some(l) if !l.solid_files => transparent_black(),
        _ => cx.theme().background,
    }
}

/// Sidebars, status bar, cards.
pub fn panel(cx: &App) -> Hsla {
    look(cx).map_or(cx.theme().sidebar, |l| shade(l, 0.14))
}

/// The status bar and what is dressed like it.
pub fn status(cx: &App) -> Hsla {
    look(cx).map_or(cx.theme().status_bar, |l| shade(l, 0.14))
}

/// The title bar; `solid` is its colour without a material.
pub fn title(solid: Hsla, cx: &App) -> Hsla {
    look(cx).map_or(solid, |l| shade(l, 0.2))
}

/// The active tab's sheet; None without a material.
pub fn tab(cx: &App) -> Option<Hsla> {
    look(cx).map(|_| cx.theme().foreground.opacity(RAISE))
}

/// A sample of a preset for the settings: the material over two stripes.
pub fn sample(g: &Glass, cx: &App) -> Div {
    let t = cx.theme();
    let look = resolve(g, rgb3(t.background), rgb3(t.foreground), rgb3(t.muted_foreground), t.mode.is_dark());
    let whole = || div().absolute().inset_0();
    // Blur cannot be shown over a picture of ours; a softer border between
    // the stripes hints at it.
    let soft = matches!(look.behind, WindowBackgroundAppearance::Blurred | WindowBackgroundAppearance::MicaBackdrop);
    let (warm, cold) = (hex3(0xE5522B), hex3(0x2B6CE5));
    let stripes = if soft {
        whole().bg(linear_gradient(
            180.,
            linear_color_stop(paint(warm, 1.), 0.25),
            linear_color_stop(paint(cold, 1.), 0.75),
        ))
    } else {
        whole().flex().flex_col().child(div().flex_1().bg(paint(warm, 1.))).child(div().flex_1().bg(paint(cold, 1.)))
    };
    div().relative().overflow_hidden().child(stripes).child(picture(&look, look.opacity, size(px(TILE.0 as f32), px(TILE.1 as f32)), &whole))
}

#[cfg(test)]
mod tests {
    use super::{Glass, MUTED, PRESETS, TEXT, contrast, grounds, hex3, resolve};
    use core::prelude::v1::test;

    /// Every preset over every palette, at any opacity, keeps the text
    /// readable over a white and a black desktop.
    #[test]
    fn text_stays_readable() {
        let carbon = crate::design::tokens::DesignTokens::CARBON.legacy_six();
        let palettes = crate::themes::PRESETS
            .iter()
            .map(|p| (p.key, p.dark, p.colors))
            .chain([("carbon tokens", true, carbon)]);
        for (palette, dark, c) in palettes {
            let (bg, fg, muted) = (hex3(c[0]), hex3(c[2]), hex3(c[3]));
            if contrast(fg, bg) < TEXT {
                continue;
            }
            for key in PRESETS.iter().map(|p| p.0).chain(["custom"]) {
                for opacity in [None, Some(0.), Some(0.6), Some(1.)] {
                    let g = Glass { on: true, preset: key.into(), opacity, tint: "ffee00".into(), shine: 1., ..Default::default() };
                    let look = resolve(&g, bg, fg, muted, dark);
                    for on in grounds(look.tint, look.opacity, &look.sheens, 1., fg) {
                        let (t, m) = (contrast(fg, on), contrast(look.muted, on));
                        let what = format!("{palette}/{key}/{opacity:?}: {t:.2} {m:.2} at {}", look.opacity);
                        // A solid background with the theme's own text is as good as it gets.
                        assert!(t >= TEXT - 0.01 || look.opacity == 1., "{what}");
                        assert!(m >= MUTED - 0.01 || look.muted == fg, "{what}");
                    }
                }
            }
        }
    }

    #[test]
    fn opacity_is_kept_when_it_can_be() {
        let look = |opacity| {
            let g = Glass { on: true, preset: "frosted".into(), opacity, ..Default::default() };
            resolve(&g, hex3(0x111111), hex3(0xE7E7E7), hex3(0xA1A1AA), true)
        };
        assert_eq!(look(Some(0.85)).opacity, 0.85);
        // Too thin for the text: raised, but still glass.
        let thin = look(Some(0.3)).opacity;
        assert!(thin > 0.5 && thin < 0.8, "{thin}");
    }
}
