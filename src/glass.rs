//! Window materials: glass that lets the desktop show through, and metal.
//!
//! The material is painted once, behind everything, by the root of a main
//! window (`sync` + `layer`); panels lie on it as thin shades (`panel`,
//! `title`, `canvas`...). Theme colours stay opaque, so menus, dialogs and
//! other windows do not change. What is behind the window is unknown, so
//! `resolve` checks the text against both a white and a black desktop and
//! raises the opacity until it stays readable.

use std::cell::OnceCell;
use std::sync::Arc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// The part of `appearance.json` about materials.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Glass {
    pub on: bool,
    /// A `PRESETS` key, a legacy v0.8 preset key, or "custom" for the fields below.
    pub preset: String,
    /// 0..1; None = the preset's own.
    pub opacity: Option<f32>,
    /// The file area keeps the theme's solid background.
    pub solid_files: bool,
    /// Own material: colour (RGB hex), blur behind the window, shine 0..1.
    pub tint: String,
    pub blur: bool,
    pub shine: f32,
    /// Treat low contrast explicitly (`Warn` never changes the requested opacity).
    pub contrast_policy: crate::design::style::ContrastPolicy,
    /// Second colour of the vertical tint gradient (RGB hex).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tint_bottom: Option<String>,
    /// Strength of the 1px lit top rim highlight, 0..1.
    pub rim: f32,
    /// Custom wallpaper image for the experimental Wallpaper Glass preset
    /// (local-only path; shared theme export must omit it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper_path: Option<String>,
    /// Blur radius applied to the wallpaper, 0..=48.
    #[serde(default = "default_wallpaper_blur")]
    pub wallpaper_blur: u32,
    /// Saturation boost applied to the wallpaper, 0..=2.5.
    #[serde(default = "default_wallpaper_saturation")]
    pub wallpaper_saturation: f32,
}

fn default_wallpaper_blur() -> u32 {
    18
}

fn default_wallpaper_saturation() -> f32 {
    1.35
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
            contrast_policy: crate::design::style::ContrastPolicy::Warn,
            tint_bottom: None,
            rim: 0.0,
            wallpaper_path: None,
            wallpaper_blur: default_wallpaper_blur(),
            wallpaper_saturation: default_wallpaper_saturation(),
        }
    }
}

/// Materials from v0.8 kept readable in old `appearance.json` files.
const LEGACY_PRESETS: [&str; 8] = [
    "liquid",
    "satin",
    "smoked",
    "amber",
    "pearl",
    "obsidian",
    "chrome",
    "aluminium",
];

impl Glass {
    /// Keep a stored choice portable; legacy materials still resolve as before.
    pub fn effective_preset(&self) -> &str {
        match self.preset.as_str() {
            "custom" => "custom",
            "mica" => "mica",
            key if presets().any(|(k, _)| k == key) => key,
            key if LEGACY_PRESETS.contains(&key) => key,
            _ => "frosted",
        }
    }

    fn with_preset(&self, key: &str) -> Self {
        if self.effective_preset() == key {
            return self.clone();
        }
        Self { preset: key.into(), opacity: None, ..self.clone() }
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
    /// Blurred wallpaper image is painted under the tint overlay.
    use_wallpaper: bool,
}

/// (key, name); "mica" only where Windows has it.
pub const PRESETS: [(&str, &str); 4] = [
    ("frosted", "Системное размытие"),
    ("clear", "Прозрачное стекло"),
    ("mica", "Mica"),
    ("wallpaper", "Обои (эксп.)"),
];

/// The presets this system can show.
pub fn presets() -> impl Iterator<Item = (&'static str, &'static str)> {
    PRESETS.into_iter().filter(|(key, _)| *key != "mica" || mica_available())
}

#[cfg(windows)]
pub fn mica_available() -> bool {
    static BUILD: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *BUILD.get_or_init(folderfox_win::win_extras::windows_build) >= 22621
}

#[cfg(not(windows))]
pub fn mica_available() -> bool {
    false
}

/// Metals cover the window: there is no opacity to choose.
pub fn is_metal(key: &str) -> bool {
    matches!(key, "chrome" | "aluminium")
}

/// Default opacity of `g`'s active preset when `g.opacity` is `None`.
pub fn default_opacity(g: &Glass, dark: bool) -> f32 {
    material(g, dark).opacity
}

fn material(g: &Glass, dark: bool) -> Material {
    use WindowBackgroundAppearance::{Blurred, MicaBackdrop, Opaque, Transparent};
    // Shine is white on dark glass and stronger on light glass, where white
    // hardly shows.
    let lit = |a: f32| if dark { a } else { (a * 3.).min(0.9) };
    let plain = |tint, weight, opacity, behind| Material {
        tint,
        weight,
        opacity,
        behind,
        sheens: Vec::new(),
        brushed: false,
        use_wallpaper: false,
    };
    match g.effective_preset() {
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
        "mica" => plain(
            WHITE,
            0.,
            0.55,
            if mica_available() { MicaBackdrop } else { Blurred },
        ),
        "wallpaper" => Material {
            use_wallpaper: true,
            ..plain(WHITE, 0., 0.72, Opaque)
        },
        "custom" => {
            let shine = g.shine.clamp(0., 1.);
            Material {
                sheens: vec![down(0., 0.5, (WHITE, lit(0.16) * shine), (WHITE, 0.))],
                ..plain(
                    parse_hex(&g.tint).unwrap_or(WHITE),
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
    pub requested_opacity: f32,
    /// Final opacity: raised only under `ContrastPolicy::Protect`.
    pub opacity: f32,
    pub solid_files: bool,
    /// The blurred wallpaper image is painted under the tint overlay.
    pub use_wallpaper: bool,
    pub contrast_policy: crate::design::style::ContrastPolicy,
    /// Worst-case contrast ratio of the main text over white and black desktops.
    pub min_contrast: f32,
    /// Whether `min_contrast` is below the AA text threshold.
    pub contrast_warning: bool,
    tint: Rgb3,
    tint_bottom: Option<Rgb3>,
    rim: f32,
    sheens: Vec<Sheen>,
    brushed: bool,
    dark: bool,
    /// Secondary text, pulled towards the main text as far as needed.
    muted: Rgb3,
}

#[derive(Default)]
struct Current {
    look: Option<Look>,
    base: Option<[Hsla; 6]>,
    /// Only resolve the gallery when it is open. Theme or material edits
    /// replace this global, so scrolling never reruns the contrast search.
    samples: OnceCell<Vec<(Glass, &'static str, Look)>>,
}

impl Global for Current {}

pub fn look(cx: &App) -> Option<&Look> {
    cx.try_global::<Current>().and_then(|c| c.look.as_ref())
}

fn hex3(rgb: u32) -> Rgb3 {
    [16, 8, 0].map(|s| ((rgb >> s) & 0xFF) as f32 / 255.)
}

fn parse_hex(raw: &str) -> Option<Rgb3> {
    let text = raw.trim();
    let text = text.strip_prefix('#').unwrap_or(text);
    u32::from_str_radix(text, 16).ok().map(hex3)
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

/// Keep the warm dark ink on light accents. Some mid-tones require pure black.
pub fn text_on(c: Hsla) -> Hsla {
    let bg = rgb3(c);
    let ink = hex3(crate::design::tokens::DesignTokens::CARBON.on_accent);
    if contrast(WHITE, bg) >= contrast(BLACK, bg) {
        paint(WHITE, 1.)
    } else if contrast(ink, bg) >= TEXT {
        paint(ink, 1.)
    } else {
        paint(BLACK, 1.)
    }
}

/// An imported selection can be an opaque colour unrelated to the theme
/// background. Keep its colour and only change ink that would disappear.
pub fn selection_ink(bg: Hsla, selection: Hsla, fg: Hsla, muted: Hsla) -> (Hsla, Hsla) {
    let surface = mix(rgb3(bg), rgb3(selection), selection.a);
    let text = if contrast(rgb3(fg), surface) >= TEXT { fg } else { text_on(paint(surface, 1.)) };
    let detail = if contrast(rgb3(muted), surface) >= TEXT { muted } else { text };
    (text, detail)
}

/// How much the sheet of the active tab is lifted off the material.
const RAISE: f32 = 0.07;
const ROW_HOVER: f32 = 0.08;
const BUTTON_HOVER: f32 = 0.12;

/// Active tabs, row and button hovers, and file selections are separate layers.
/// Checks both the top tint and (when a 2-stop vertical gradient is active) the
/// bottom tint against both white and black desktops.
fn grounds(
    tint: Rgb3,
    tint_bottom: Option<Rgb3>,
    opacity: f32,
    sheens: &[Sheen],
    strength: f32,
    fg: Rgb3,
    selection: Hsla,
) -> impl Iterator<Item = Rgb3> + '_ {
    // Opaque selections have their own ink and cannot be improved by
    // changing the opacity of the surface underneath them.
    let selected = rgb3(selection);
    let alpha = if selection.a >= 1. { 0. } else { selection.a };
    let stops = [Some(tint), tint_bottom];
    [WHITE, BLACK].into_iter().flat_map(move |desktop| {
        stops.into_iter().flatten().flat_map(move |stop| {
            let base = mix(desktop, stop, opacity);
            let ends = sheens
                .iter()
                .flat_map(|s| [s.from, s.to])
                .map(move |(c, a)| mix(base, c, a * strength));
            std::iter::once(base).chain(ends)
        })
    }).flat_map(move |c| [
        c, mix(c, fg, RAISE), mix(c, fg, ROW_HOVER), mix(c, fg, BUTTON_HOVER), mix(c, selected, alpha),
    ])
}

const TEXT: f32 = 4.5;
// Keep a small margin for rounding in the desktop compositor.
const TARGET: f32 = TEXT + 0.1;

fn resolve(g: &Glass, bg: Rgb3, fg: Rgb3, muted: Rgb3, dark: bool, selection: Hsla) -> Look {
    resolve_with(g, None, bg, fg, muted, dark, selection)
}

fn resolve_with(
    g: &Glass,
    surface: Option<&crate::design::style::DesignSurface>,
    bg: Rgb3,
    fg: Rgb3,
    muted: Rgb3,
    dark: bool,
    selection: Hsla,
) -> Look {
    use crate::design::style::{ContrastPolicy, SurfaceMode};

    let mut m = material(g, dark);
    let mut policy = g.contrast_policy;
    let mut solid_files = g.solid_files;
    let mut raw_bottom = g.tint_bottom.as_deref().and_then(parse_hex);
    let mut rim = g.rim.clamp(0., 1.);
    let mut opacity_pref = g.opacity;

    // When a DesignSurface is supplied (either from the active Theme v2 or from
    // the user's explicit Appearance::design.surface override), its fields are
    // authoritative so explicit `Warn`, `solid_files = false`, `rim = 0`, and
    // `opacity = 0` are respected verbatim instead of being shadowed by defaults.
    if let Some(s) = surface {
        policy = s.contrast_policy;
        solid_files = s.solid_files;
        raw_bottom = s.tint_bottom.as_deref().and_then(parse_hex);
        rim = s.rim.clamp(0., 1.);
        opacity_pref = Some(s.opacity.clamp(0., 1.));
        let top = s.tint_top.as_deref().and_then(parse_hex);
        match s.mode {
            SurfaceMode::Solid => {
                // Opaque solid surface (optionally carrying a 2-stop tint or rim).
                m = Material {
                    tint: top.unwrap_or(bg),
                    weight: 1.0,
                    opacity: 1.0,
                    behind: WindowBackgroundAppearance::Opaque,
                    sheens: Vec::new(),
                    brushed: false,
                    use_wallpaper: false,
                };
            }
            SurfaceMode::Blur => {
                if !(g.on && g.effective_preset() == "clear") {
                    m.behind = WindowBackgroundAppearance::Blurred;
                }
                m.use_wallpaper = false;
                if let Some(top) = top {
                    m.tint = top;
                    m.weight = 0.25;
                }
            }
            SurfaceMode::Mica => {
                m.behind = if mica_available() {
                    WindowBackgroundAppearance::MicaBackdrop
                } else {
                    WindowBackgroundAppearance::Blurred
                };
                m.use_wallpaper = false;
                if let Some(top) = top {
                    m.tint = top;
                    m.weight = 0.25;
                }
            }
            SurfaceMode::Wallpaper => {
                // Wallpaper glass paints the blurred wallpaper over an opaque window;
                // only the tint overlay's opacity (0..=1) comes from the surface.
                m.behind = WindowBackgroundAppearance::Opaque;
                m.opacity = 0.72;
                m.use_wallpaper = true;
                if let Some(top) = top {
                    m.tint = top;
                    m.weight = 0.25;
                }
            }
        }
    }

    // The experimental wallpaper preset triggers the same engine unless an
    // explicit Solid surface replaced the material.
    if g.on
        && g.effective_preset() == "wallpaper"
        && !matches!(surface.map(|s| s.mode), Some(SurfaceMode::Solid))
    {
        m.behind = WindowBackgroundAppearance::Opaque;
        m.opacity = 0.72;
        m.use_wallpaper = true;
    }

    if policy == ContrastPolicy::HighContrast {
        // Flat theme background: never let a material reduce the text contrast.
        m.behind = WindowBackgroundAppearance::Opaque;
        m.tint = bg;
        m.weight = 1.0;
        m.opacity = 1.0;
        m.sheens.clear();
        m.brushed = false;
        m.use_wallpaper = false;
        opacity_pref = Some(1.0);
        raw_bottom = None;
        rim = 0.0;
    }

    let use_wallpaper = m.use_wallpaper;
    let opaque_solid = m.behind == WindowBackgroundAppearance::Opaque && !use_wallpaper;
    let wanted = if opaque_solid {
        1.
    } else {
        opacity_pref.unwrap_or(m.opacity).clamp(0., 1.)
    };

    let (opacity, tint, tint_bottom, sheens, min_contrast) = match policy {
        ContrastPolicy::HighContrast => {
            let min = contrast(fg, bg);
            (1.0, bg, None, Vec::new(), min)
        }
        ContrastPolicy::Protect => {
            let readable =
                |tint: Rgb3, bottom: Option<Rgb3>, opacity: f32, strength: f32, text: Rgb3| {
                    grounds(tint, bottom, opacity, &m.sheens, strength, fg, selection)
                        .all(|c| contrast(text, c) >= TARGET)
                };
            // First a denser glass, then a weaker effect; plain background at last.
            let mut best = (1., 0., bg, None);
            'found: for strength in [1., 0.8, 0.6, 0.4, 0.2] {
                let tint = mix(bg, m.tint, m.weight * strength);
                let bottom = raw_bottom.map(|b| mix(bg, b, strength));
                let mut opacity = wanted.max(0.3);
                while opacity <= wanted.max(0.9) + 0.001 {
                    if readable(tint, bottom, opacity, strength, fg) {
                        best = (opacity.min(1.), strength, tint, bottom);
                        break 'found;
                    }
                    opacity += 0.01;
                }
            }
            let (opacity, strength, tint, tint_bottom) = best;
            let mut sheens = m.sheens;
            for s in &mut sheens {
                s.from.1 *= strength;
                s.to.1 *= strength;
            }
            let min = grounds(tint, tint_bottom, opacity, &sheens, 1., fg, selection)
                .map(|c| contrast(fg, c))
                .fold(f32::INFINITY, f32::min);
            (opacity, tint, tint_bottom, sheens, min)
        }
        // Warn (default): the opacity slider is never silently raised above what
        // was asked for (preserving the full 0..=1 range); low contrast is reported instead.
        ContrastPolicy::Warn => {
            let opacity = wanted.clamp(0.0, 1.0);
            let tint = mix(bg, m.tint, m.weight);
            let sheens = m.sheens;
            let min = grounds(tint, raw_bottom, opacity, &sheens, 1., fg, selection)
                .map(|c| contrast(fg, c))
                .fold(f32::INFINITY, f32::min);
            (opacity, tint, raw_bottom, sheens, min)
        }
    };

    let muted = (0..=10)
        .map(|i| mix(muted, fg, i as f32 / 10.))
        .find(|c| {
            grounds(tint, tint_bottom, opacity, &sheens, 1., fg, selection)
                .all(|on| contrast(*c, on) >= TARGET)
        })
        .unwrap_or(fg);
    let contrast_warning = policy != ContrastPolicy::HighContrast && min_contrast < TEXT;
    Look {
        behind: m.behind,
        requested_opacity: wanted,
        opacity,
        solid_files,
        use_wallpaper,
        contrast_policy: policy,
        min_contrast,
        contrast_warning,
        tint,
        tint_bottom,
        rim,
        sheens,
        brushed: m.brushed,
        dark,
        muted,
    }
}

/// True when a `DesignSurface` (either from theme or user override) is active.
pub fn surface_is_active(g: &Glass, surface: Option<&crate::design::style::DesignSurface>) -> bool {
    use crate::design::style::SurfaceMode;
    match surface {
        Some(s) => match s.mode {
            SurfaceMode::Solid => {
                s.tint_top.is_some() || s.tint_bottom.is_some() || s.rim > 0.0
            }
            SurfaceMode::Blur | SurfaceMode::Mica | SurfaceMode::Wallpaper => true,
        },
        None => g.on,
    }
}

/// Makes `g` (and optional `DesignSurface` from `Appearance::effective_design`)
/// the current material over the theme just applied. Called at the end of
/// `show_appearance`, after the theme has got its colours.
pub fn apply_surface(
    g: &Glass,
    surface: Option<&crate::design::style::DesignSurface>,
    cx: &mut App,
) {
    let active = surface_is_active(g, surface);
    let look = active.then(|| {
        let t = cx.theme();
        resolve_with(
            g,
            surface,
            rgb3(t.background),
            rgb3(t.foreground),
            rgb3(t.muted_foreground),
            t.mode.is_dark(),
            t.list_active,
        )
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
        let hover = fg.opacity(BUTTON_HOVER);
        (t.secondary_hover, t.button_hover, t.button_secondary_hover) = (hover, hover, hover);
        let chosen = t.list_active;
        (t.secondary_active, t.button_active, t.button_secondary_active) = (chosen, chosen, chosen);
        (t.accent, t.list_hover, t.sidebar_accent) = (fg.opacity(0.11), fg.opacity(ROW_HOVER), fg.opacity(0.11));
    }
    if let Some(look) = &look {
        if look.use_wallpaper {
            let custom = g
                .wallpaper_path
                .as_deref()
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(std::path::PathBuf::from);
            crate::wallpaper::ensure_loaded(
                custom,
                look.dark,
                g.wallpaper_blur,
                g.wallpaper_saturation,
                cx,
            );
        } else {
            crate::wallpaper::release_gpu_memory(cx);
        }
    } else {
        crate::wallpaper::release_gpu_memory(cx);
    }
    cx.set_global(Current { look, base, samples: OnceCell::new() });
}

/// Frees the wallpaper GPU texture (e.g. when hiding to the tray).
pub fn release_gpu_memory(cx: &mut App) {
    crate::wallpaper::release_gpu_memory(cx);
}

/// Restores the wallpaper GPU texture if Wallpaper Glass is active and its
/// texture was released (e.g. when reopening a window from the system tray).
pub fn ensure_gpu_ready(cx: &mut App) {
    let Some(active) = look(cx) else { return };
    if !active.use_wallpaper {
        return;
    }
    let dark = active.dark;
    let Some(appearance) = cx.try_global::<crate::settings::Appearance>().cloned() else {
        return;
    };
    let g = &appearance.glass;
    let custom = g
        .wallpaper_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(std::path::PathBuf::from);
    crate::wallpaper::ensure_loaded(
        custom,
        dark,
        g.wallpaper_blur,
        g.wallpaper_saturation,
        cx,
    );
}

/// The theme's base colours without the changes made for the material.
pub fn base_of(cx: &App) -> [Hsla; 6] {
    cx.try_global::<Current>().and_then(|c| c.base).unwrap_or_else(|| crate::themes::base_of(cx.theme()))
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
    let wallpaper = if look.use_wallpaper {
        crate::wallpaper::current_image(cx)
    } else {
        None
    };
    Some(whole().overflow_hidden().child(picture(
        look,
        look.opacity,
        window.viewport_size(),
        &whole,
        wallpaper,
    )))
}

/// Tint, reflections and a lit upper edge, each the shape of `whole`.
fn picture(
    look: &Look,
    opacity: f32,
    area: Size<Pixels>,
    whole: &dyn Fn() -> Div,
    wallpaper: Option<Arc<RenderImage>>,
) -> Div {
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
    let edge = if look.rim > 0.0 {
        (if look.dark { 0.35 } else { 0.8 }) * look.rim
    } else if look.dark {
        0.1
    } else {
        0.6
    };
    let base = match look.tint_bottom {
        Some(bottom) => whole().bg(linear_gradient(
            180.,
            linear_color_stop(paint(look.tint, opacity), 0.),
            linear_color_stop(paint(bottom, opacity), 1.),
        )),
        None => whole().bg(paint(look.tint, opacity)),
    };
    let root = whole().when_some(wallpaper, |d, image| {
        d.child(
            img(ImageSource::Render(image))
                .absolute()
                .inset_0()
                .size_full()
                .object_fit(ObjectFit::Cover),
        )
    });
    root.child(base)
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

/// The current tile uses exactly the same material as the window. All other
/// tiles show what selecting them will do, including the solid list option.
pub fn samples(cx: &App) -> &[(Glass, &'static str, Look)] {
    let Some(current) = cx.try_global::<Current>() else { return &[] };
    let Some(active) = &current.look else { return &[] };
    current.samples.get_or_init(|| {
        let g = &cx.global::<crate::settings::Appearance>().glass;
        let [bg, _, fg, muted, ..] = base_of(cx);
        presets().chain([("custom", "Своё")]).map(|(key, name)| {
            let mut shown = g.with_preset(key);
            shown.on = true;
            let look = if g.on && shown == *g {
                active.clone()
            } else {
                resolve(&shown, rgb3(bg), rgb3(fg), rgb3(muted), active.dark, cx.theme().list_active)
            };
            (shown, name, look)
        }).collect()
    })
}

/// Real file rows over the same light and dark backdrop for every material.
pub fn sample(name: &'static str, look: &Look, cx: &App) -> Div {
    use crate::i18n::tr;
    use gpui_kit::component::{Icon, IconName, h_flex, v_flex};

    let t = cx.theme();
    let [bg, _, fg, ..] = base_of(cx);
    let whole = || div().absolute().inset_0();
    let backdrop = whole().bg(linear_gradient(
        130.,
        linear_color_stop(rgb(0x295a7b), 0.1),
        linear_color_stop(rgb(0xf7c69a), 0.9),
    ));
    let muted = paint(look.muted, 1.);
    let (active_fg, active_muted) = selection_ink(bg, t.list_active, fg, muted);
    let row = |icon: IconName, name: &'static str, detail: &'static str, selected: bool| {
        h_flex()
            .items_center()
            .gap_1()
            .px_1()
            .py_0p5()
            .rounded_sm()
            .when(selected, |d| d.bg(t.list_active).text_color(active_fg))
            .child(Icon::new(icon).size_3().text_color(if selected { t.primary } else { fg }))
            .child(div().flex_1().min_w_0().truncate().child(name))
            .child(div().text_color(if selected { active_muted } else { muted }).child(detail))
    };
    let list = v_flex()
        .relative()
        .gap_0p5()
        .p_1p5()
        .text_size(crate::ui::s(11.))
        .text_color(fg)
        .when(look.solid_files, |d| d.bg(bg))
        .child(row(IconName::Folder, tr("Проекты"), "12.04", false))
        .child(row(IconName::File, tr("План.md"), "14.04", true));
    v_flex()
        .relative()
        .overflow_hidden()
        .child(backdrop)
        .child(picture(
            look,
            look.opacity,
            size(px(TILE.0 as f32), px(TILE.1 as f32)),
            &whole,
            if look.use_wallpaper {
                crate::wallpaper::current_image(cx)
            } else {
                None
            },
        ))
        .child(
            div()
                .relative()
                .px_2()
                .py_1()
                .bg(shade(look, 0.2))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .truncate()
                .child(tr(name)),
        )
        .child(list)
}

#[cfg(test)]
mod tests {
    use super::{Glass, PRESETS, TEXT, contrast, grounds, hex3, resolve};
    use core::prelude::v1::test;
    use crate::design::style::ContrastPolicy;

    #[test]
    fn explicit_selections_keep_metadata_readable_without_flattening_glass() {
        use crate::themes::color;
        let (bg, fg, muted) = (color(0x1b2431), color(0xf3f4fa), color(0xb5c9d7));
        let g = Glass { on: true, preset: "clear".into(), ..Default::default() };
        for selected in [color(0x1b7056), color(0x6726ab), color(0xffddee)] {
            let (ink, note) = super::selection_ink(bg, selected, fg, muted);
            for c in [ink, note] {
                assert!(contrast(super::rgb3(c), super::rgb3(selected)) >= TEXT);
            }
            let look = resolve(&g, super::rgb3(bg), super::rgb3(fg), super::rgb3(muted), true, selected);
            assert!(look.opacity < 1.);
        }
    }

    #[test]
    fn only_a_different_material_resets_manual_opacity() {
        let g = Glass { on: true, preset: "liquid".into(), opacity: Some(1.), ..Default::default() };
        assert_eq!(g.with_preset("liquid"), g);
        assert_eq!(g.with_preset("clear").opacity, None);
        for legacy in super::LEGACY_PRESETS {
            let old = Glass { preset: legacy.into(), ..Default::default() };
            assert_eq!(old.effective_preset(), legacy);
            assert_eq!(old.with_preset(legacy), old);
        }
        let stored = Glass { preset: "mica".into(), ..g };
        assert_eq!(stored.effective_preset(), "mica");
        assert_eq!(stored.with_preset("mica"), stored);
        if !super::mica_available() {
            let look = resolve(
                &stored,
                hex3(0x111111),
                hex3(0xE7E7E7),
                hex3(0xA1A1AA),
                true,
                crate::themes::color(0xe5714a).opacity(0.18),
            );
            assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Blurred);
        }
    }

    /// Every preset over every palette, at any opacity, keeps the text
    /// readable over a white and a black desktop under the Protect policy.
    #[test]
    fn text_stays_readable() {
        let palettes = crate::themes::PRESETS
            .iter()
            .map(|p| (p.key, p.dark, p.colors))
            .chain([
                ("stock dark", true, [0x0a0a0a, 0, 0xfafafa, 0xa3a3a3, 0, 0]),
                ("stock light", false, [0xffffff, 0, 0x0a0a0a, 0x737373, 0, 0]),
            ]);
        for (palette, dark, c) in palettes {
            let (bg, fg, muted) = (hex3(c[0]), hex3(c[2]), hex3(c[3]));
            assert!(contrast(fg, bg) >= TEXT, "{palette}");
            for key in PRESETS
                .iter()
                .map(|p| p.0)
                .chain(super::LEGACY_PRESETS)
                .chain(["custom"])
            {
                for opacity in [None, Some(0.), Some(0.6), Some(1.)] {
                    let g = Glass {
                        on: true,
                        preset: key.into(),
                        opacity,
                        tint: "ffee00".into(),
                        shine: 1.,
                        contrast_policy: ContrastPolicy::Protect,
                        ..Default::default()
                    };
                    let selected = crate::themes::color(0xe5714a).opacity(0.18);
                    let look = resolve(&g, bg, fg, muted, dark, selected);
                    for on in grounds(look.tint, look.tint_bottom, look.opacity, &look.sheens, 1., fg, selected) {
                        let (t, m) = (contrast(fg, on), contrast(look.muted, on));
                        let what = format!("{palette}/{key}/{opacity:?}: {t:.2} {m:.2} at {}", look.opacity);
                        assert!(t >= TEXT && m >= TEXT, "{what}");
                    }
                    assert!(!look.contrast_warning, "{palette}/{key}/{opacity:?}");
                }
            }
        }
    }

    #[test]
    fn protect_policy_raises_opacity_until_readable() {
        let look = |opacity| {
            let g = Glass {
                on: true,
                preset: "frosted".into(),
                opacity,
                contrast_policy: ContrastPolicy::Protect,
                ..Default::default()
            };
            resolve(
                &g,
                hex3(0x111111),
                hex3(0xE7E7E7),
                hex3(0xA1A1AA),
                true,
                crate::themes::color(0xe5714a).opacity(0.18),
            )
        };
        assert_eq!(look(Some(0.85)).opacity, 0.85);
        // Too thin for the text: raised, but still glass.
        let thin = look(Some(0.3));
        assert!(thin.opacity > 0.5 && thin.opacity < 0.8, "{}", thin.opacity);
        assert_eq!(thin.requested_opacity, 0.3);
        assert!(thin.min_contrast >= TEXT, "{}", thin.min_contrast);
        assert!(!thin.contrast_warning);
        let zero = look(Some(0.));
        assert_eq!(zero.requested_opacity, 0.);
        assert_eq!(zero.opacity, thin.opacity);
    }

    #[test]
    fn warn_policy_never_raises_opacity_and_reports_low_contrast() {
        let g = Glass {
            on: true,
            preset: "frosted".into(),
            opacity: Some(0.2),
            contrast_policy: ContrastPolicy::Warn,
            ..Default::default()
        };
        let look = resolve(
            &g,
            hex3(0x111111),
            hex3(0xE7E7E7),
            hex3(0xA1A1AA),
            true,
            crate::themes::color(0xe5714a).opacity(0.18),
        );
        assert_eq!(look.opacity, 0.2);
        assert_eq!(look.requested_opacity, 0.2);
        assert_eq!(look.contrast_policy, ContrastPolicy::Warn);
        assert!(look.contrast_warning, "thin glass must warn: {}", look.min_contrast);
        assert!(look.min_contrast < TEXT, "{}", look.min_contrast);
        // The slider still responds all the way up to full opacity.
        let solid = Glass { opacity: Some(1.), ..g };
        let solid_look = resolve(
            &solid,
            hex3(0x111111),
            hex3(0xE7E7E7),
            hex3(0xA1A1AA),
            true,
            crate::themes::color(0xe5714a).opacity(0.18),
        );
        assert_eq!(solid_look.opacity, 1.0);
    }

    #[test]
    fn wallpaper_preset_and_surface_use_opaque_backdrop_and_honor_opacity() {
        use crate::design::style::{DesignSurface, SurfaceMode};
        let (bg, fg, muted) = (hex3(0x111111), hex3(0xE7E7E7), hex3(0xA1A1AA));
        let selected = crate::themes::color(0xe5714a).opacity(0.18);
        let g = Glass {
            on: true,
            preset: "wallpaper".into(),
            opacity: Some(0.4),
            contrast_policy: ContrastPolicy::Warn,
            ..Default::default()
        };
        let look = resolve(&g, bg, fg, muted, true, selected);
        assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
        assert!(look.use_wallpaper);
        assert_eq!(look.opacity, 0.4);
        assert_eq!(look.requested_opacity, 0.4);

        let default_look = resolve(
            &Glass { opacity: None, ..g.clone() },
            bg,
            fg,
            muted,
            true,
            selected,
        );
        assert_eq!(default_look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
        assert!(default_look.use_wallpaper);
        assert_eq!(default_look.opacity, 0.72);

        let surface = DesignSurface {
            mode: SurfaceMode::Wallpaper,
            opacity: 0.35,
            tint_top: Some("#102030".into()),
            tint_bottom: None,
            rim: 0.0,
            solid_files: false,
            contrast_policy: ContrastPolicy::Warn,
        };
        let look = super::resolve_with(
            &Glass { on: false, ..Default::default() },
            Some(&surface),
            bg,
            fg,
            muted,
            true,
            selected,
        );
        assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
        assert!(look.use_wallpaper);
        assert_eq!(look.opacity, 0.35);
        assert_eq!(look.requested_opacity, 0.35);

        let hc = Glass {
            contrast_policy: ContrastPolicy::HighContrast,
            ..g
        };
        let look = resolve(&hc, bg, fg, muted, true, selected);
        assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
        assert!(!look.use_wallpaper);
        assert_eq!(look.opacity, 1.0);
        assert_eq!(look.requested_opacity, 1.0);
        assert_eq!(look.tint, bg);

        let hc_surface = DesignSurface {
            contrast_policy: ContrastPolicy::HighContrast,
            ..surface
        };
        let look = super::resolve_with(
            &Glass { on: false, ..Default::default() },
            Some(&hc_surface),
            bg,
            fg,
            muted,
            true,
            selected,
        );
        assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
        assert!(!look.use_wallpaper);
        assert_eq!(look.opacity, 1.0);
        assert_eq!(look.requested_opacity, 1.0);
        assert_eq!(look.tint, bg);
    }

    #[test]
    fn high_contrast_policy_forces_opaque_theme_background() {
        let g = Glass {
            on: true,
            preset: "clear".into(),
            opacity: Some(0.25),
            tint_bottom: Some("ff0000".into()),
            rim: 1.0,
            contrast_policy: ContrastPolicy::HighContrast,
            ..Default::default()
        };
        let (bg, fg) = (hex3(0x111111), hex3(0xE7E7E7));
        let look = resolve(
            &g,
            bg,
            fg,
            hex3(0xA1A1AA),
            true,
            crate::themes::color(0xe5714a).opacity(0.18),
        );
        assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
        assert_eq!(look.opacity, 1.0);
        assert_eq!(look.requested_opacity, 1.0);
        assert_eq!(look.contrast_policy, ContrastPolicy::HighContrast);
        assert!(!look.contrast_warning);
        assert_eq!(look.tint, bg);
        assert_eq!(look.tint_bottom, None);
        assert_eq!(look.rim, 0.0);
        assert_eq!(look.sheens.len(), 0);
        assert!((look.min_contrast - contrast(fg, bg)).abs() < 1e-6);
    }

    #[test]
    fn surface_carries_opaque_gradient_rim_and_engine_mode() {
        use crate::design::style::{DesignSurface, SurfaceMode};
        let base = DesignSurface {
            mode: SurfaceMode::Solid,
            opacity: 0.8,
            tint_top: Some("102030".into()),
            tint_bottom: Some("#405060".into()),
            rim: 0.5,
            solid_files: true,
            contrast_policy: ContrastPolicy::Warn,
        };
        let g = Glass { on: false, ..Default::default() };
        let look = super::resolve_with(
            &g,
            Some(&base),
            hex3(0x111111),
            hex3(0xE7E7E7),
            hex3(0xA1A1AA),
            true,
            crate::themes::color(0xe5714a).opacity(0.18),
        );
        assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Opaque);
        assert_eq!(look.opacity, 1.0);
        for (got, want) in look.tint.iter().zip(hex3(0x102030)) {
            assert!((*got - want).abs() < 1e-6, "{got} != {want}");
        }
        assert_eq!(look.tint_bottom, Some(hex3(0x405060)));
        assert_eq!(look.rim, 0.5);
        assert!(look.solid_files);
        let blur = DesignSurface {
            mode: SurfaceMode::Blur,
            ..base.clone()
        };
        let look = super::resolve_with(
            &g,
            Some(&blur),
            hex3(0x111111),
            hex3(0xE7E7E7),
            hex3(0xA1A1AA),
            true,
            crate::themes::color(0xe5714a).opacity(0.18),
        );
        assert_eq!(look.behind, gpui_kit::WindowBackgroundAppearance::Blurred);
        assert_eq!(look.opacity, 0.8);
    }

    #[test]
    fn protect_guards_bright_bottom_gradient_and_warn_allows_zero_opacity() {
        use crate::design::style::{DesignSurface, SurfaceMode};
        let dark_bg = hex3(0x111111);
        let light_fg = hex3(0xF5F5F5);
        let muted = hex3(0xA1A1AA);
        let sel = crate::themes::color(0xe5714a).opacity(0.18);
        let g = Glass { on: true, ..Default::default() };

        // A white bottom tint on dark text must be mitigated by Protect so light
        // text stays legible against BOTH top and bottom gradient stops.
        let bright_bottom = DesignSurface {
            mode: SurfaceMode::Blur,
            opacity: 0.7,
            tint_top: Some("#111111".into()),
            tint_bottom: Some("#ffffff".into()),
            rim: 0.0,
            solid_files: false,
            contrast_policy: ContrastPolicy::Protect,
        };
        let protected = super::resolve_with(&g, Some(&bright_bottom), dark_bg, light_fg, muted, true, sel);
        assert!(
            protected.min_contrast >= TEXT,
            "Protect must ensure contrast >= {TEXT}, got {:.2}",
            protected.min_contrast
        );
        if let Some(b) = protected.tint_bottom {
            assert!(contrast(light_fg, b) >= TEXT, "softened bottom stop must stay readable");
        }

        // Warn preserves 0% opacity verbatim and raises contrast_warning.
        let zero_warn = DesignSurface {
            mode: SurfaceMode::Blur,
            opacity: 0.0,
            tint_top: None,
            tint_bottom: None,
            rim: 0.0,
            solid_files: false,
            contrast_policy: ContrastPolicy::Warn,
        };
        let warned = super::resolve_with(&g, Some(&zero_warn), dark_bg, light_fg, muted, true, sel);
        assert_eq!(warned.opacity, 0.0);
        assert_eq!(warned.requested_opacity, 0.0);
        assert!(warned.contrast_warning);

        // Explicit Solid surface with no tint/rim turns off window glass even if g.on is false.
        let off = DesignSurface {
            mode: SurfaceMode::Solid,
            opacity: 1.0,
            tint_top: None,
            tint_bottom: None,
            rim: 0.0,
            solid_files: false,
            contrast_policy: ContrastPolicy::Warn,
        };
        assert!(!super::surface_is_active(&Glass { on: false, ..Default::default() }, Some(&off)));
    }
}
