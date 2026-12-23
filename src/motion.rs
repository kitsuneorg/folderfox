//! Short animations of the interface and smooth wheel scrolling.
//!
//! Every animation goes through gpui's `with_animation`, which shows the end
//! state at once when `App::reduce_motion` is set, so the "Animations"
//! setting (`apply`) works for FolderFox's own effects and for the ones of
//! the widget library alike. Nothing here runs longer than `SLOW`.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::*;

/// Menus, popups, rows of a folder just opened.
pub const FAST: Duration = Duration::from_millis(130);
/// Panels and tabs, which cover more distance.
pub const SLOW: Duration = Duration::from_millis(170);

/// Fast start, soft landing.
pub fn ease(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

/// A popup that appears: fades in while it settles down from 4 px above.
pub fn pop<E: IntoElement + Styled + 'static>(id: impl Into<ElementId>, el: E) -> AnimationElement<E> {
    let travel = crate::ui::s(4.);
    el.with_animation(id, Animation::new(FAST).with_easing(ease), move |el, t| {
        el.relative().top(-travel * (1. - t)).opacity(t)
    })
}

/// New contents in an old place (another folder, another page): starts half
/// visible, so a quick walk through folders does not flicker.
pub fn fade<E: IntoElement + Styled + 'static>(id: impl Into<ElementId>, el: E) -> AnimationElement<E> {
    el.with_animation(id, Animation::new(FAST).with_easing(ease), |el, t| el.opacity(0.35 + 0.65 * t))
}

/// What the system says about animations; false until `detect` has answered.
static SYSTEM_REDUCED: AtomicBool = AtomicBool::new(false);

/// `mode` is the setting: "on", "off", or anything else = as in the system.
fn reduced(mode: &str, system: bool) -> bool {
    match mode {
        "on" => false,
        "off" => true,
        _ => system,
    }
}

/// Applies the "Animations" setting.
pub fn apply(mode: &str, cx: &mut App) {
    cx.set_reduce_motion(reduced(mode, SYSTEM_REDUCED.load(Ordering::Relaxed)));
}

/// Asks the system once, off the interface thread (Linux has to run a
/// program for it), and applies the setting again with the answer.
pub fn init(cx: &mut App) {
    cx.spawn(async move |cx| {
        let system = cx.background_spawn(async { detect() }).await;
        SYSTEM_REDUCED.store(system, Ordering::Relaxed);
        cx.update(|cx| {
            let mode = crate::settings::General::get(cx).motion;
            apply(&mode, cx);
        });
    })
    .detach();
}

#[cfg(windows)]
fn detect() -> bool {
    folderfox_win::win_extras::animations_off()
}

#[cfg(target_os = "macos")]
fn detect() -> bool {
    output("defaults", &["read", "com.apple.universalaccess", "reduceMotion"]).is_some_and(|s| s == "1")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn detect() -> bool {
    let kde = dirs::config_dir()
        .and_then(|d| std::fs::read_to_string(d.join("kdeglobals")).ok())
        .is_some_and(|t| kde_animations_off(&t));
    kde || output("gsettings", &["get", "org.gnome.desktop.interface", "enable-animations"]).is_some_and(|s| s == "false")
}

#[cfg(unix)]
fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// KDE's "instant" animation speed: `AnimationDurationFactor=0` in `[KDE]`.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
fn kde_animations_off(text: &str) -> bool {
    text.lines()
        .skip_while(|l| l.trim() != "[KDE]")
        .skip(1)
        .take_while(|l| !l.trim_start().starts_with('['))
        .filter_map(|l| l.split_once('='))
        .any(|(k, v)| k.trim() == "AnimationDurationFactor" && v.trim().parse::<f32>().is_ok_and(|f| f == 0.))
}

static SMOOTH_SCROLL: AtomicBool = AtomicBool::new(true);

pub fn set_smooth_scroll(on: bool) {
    SMOOTH_SCROLL.store(on, Ordering::Relaxed);
}

/// How fast the list catches up with the wheel (time constant, seconds).
const CATCH_UP: f32 = 0.045;

#[derive(Clone, Copy)]
struct Glide {
    target: f32,
    /// The offset set by the last step; another one means that something
    /// else (keys, scrollbar) moved the list, and the glide gives way.
    last: f32,
    at: Instant,
}

/// One step of a glide of `dt` seconds from `from` towards `target`.
fn step(from: f32, target: f32, dt: f32) -> f32 {
    let next = target + (from - target) * (-dt / CATCH_UP).exp();
    if (next - target).abs() < 0.5 { target } else { next }
}

/// Smooth vertical scrolling of one list by the mouse wheel. Touchpads send
/// exact pixels and are left alone, and so is the wheel with a modifier
/// (zoom, sideways).
#[derive(Clone, Default)]
pub struct SmoothScroll(Rc<Cell<Option<Glide>>>);

impl SmoothScroll {
    /// The layer that listens to the wheel and moves the list. It must be a
    /// child of the scrolled area's parent and come before the list, so that
    /// a step is seen in the same frame.
    pub fn layer(&self, handle: &ScrollHandle) -> impl IntoElement + use<> {
        let (state, handle) = (self.0.clone(), handle.clone());
        let (wheel_state, wheel_handle) = (state.clone(), handle.clone());
        canvas(
            move |bounds, window, _| {
                if let Some(mut g) = state.get() {
                    let off = handle.offset();
                    let now = Instant::now();
                    let target = g.target.clamp(-f32::from(handle.max_offset().y).max(0.), 0.);
                    if (f32::from(off.y) - g.last).abs() > 1. {
                        state.set(None);
                    } else {
                        let y = step(g.last, target, now.duration_since(g.at).as_secs_f32().min(0.05));
                        handle.set_offset(point(off.x, px(y)));
                        g = Glide { target, last: y, at: now };
                        if y == target {
                            state.set(None);
                        } else {
                            state.set(Some(g));
                            window.request_animation_frame();
                        }
                    }
                }
                window.insert_hitbox(bounds, HitboxBehavior::Normal)
            },
            move |_, hitbox, window, _| {
                let view = window.current_view();
                window.on_mouse_event(move |ev: &ScrollEvent, phase, window, cx| {
                    let ScrollDelta::Lines(lines) = ev.delta else { return };
                    if !phase.capture()
                        || !SMOOTH_SCROLL.load(Ordering::Relaxed)
                        || cx.reduce_motion()
                        || ev.modifiers.modified()
                        || lines.y == 0.
                        || !hitbox.should_handle_scroll(window)
                    {
                        return;
                    }
                    let max = f32::from(wheel_handle.max_offset().y);
                    if max <= 0. {
                        return;
                    }
                    let delta = f32::from(ev.delta.pixel_delta(window.line_height()).y);
                    let y = f32::from(wheel_handle.offset().y);
                    let from = wheel_state.get().filter(|g| (y - g.last).abs() <= 1.);
                    let target = (from.map_or(y, |g| g.target) + delta).clamp(-max, 0.);
                    // A wheel turned back answers at once, not after the
                    // rest of the old way.
                    let target = match from {
                        Some(g) if (g.target - y) * delta < 0. => (y + delta).clamp(-max, 0.),
                        _ => target,
                    };
                    let at = from.map_or_else(|| Instant::now() - Duration::from_millis(8), |g| g.at);
                    wheel_state.set(Some(Glide { target, last: y, at }));
                    cx.stop_propagation();
                    cx.notify(view);
                });
            },
        )
        .absolute()
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::{kde_animations_off, reduced, step};
    use core::prelude::v1::test;

    #[test]
    fn setting_wins_over_the_system() {
        assert!(!reduced("on", true));
        assert!(reduced("off", false));
        assert!(reduced("system", true));
        assert!(!reduced("", false));
    }

    #[test]
    fn kde_factor_is_read_from_its_own_section() {
        assert!(kde_animations_off("[General]\nx=1\n[KDE]\nAnimationDurationFactor=0\n"));
        assert!(!kde_animations_off("[KDE]\nAnimationDurationFactor=0.5\n"));
        assert!(!kde_animations_off("[Other]\nAnimationDurationFactor=0\n[KDE]\nSingleClick=false\n"));
        assert!(!kde_animations_off("[KDE]\nSingleClick=false\n[Other]\nAnimationDurationFactor=0\n"));
    }

    #[test]
    fn glide_arrives_without_overshoot() {
        let (mut y, mut frames) = (0., 0);
        while y != -120. {
            let next = step(y, -120., 1. / 60.);
            assert!(next <= y && next >= -120., "{y} -> {next}");
            y = next;
            frames += 1;
            assert!(frames < 30, "too slow");
        }
        assert!(frames >= 4, "a jump, not a glide");
    }

    mod wheel {
        use core::prelude::v1::test;
        use gpui_kit::{
            Context, InteractiveElement as _, IntoElement, Modifiers, ParentElement as _, Render, ScrollDelta, ScrollHandle,
            StatefulInteractiveElement as _, Styled as _, TestAppContext, Window, div, point, px,
        };

        struct Host {
            scroll: ScrollHandle,
            smooth: super::super::SmoothScroll,
        }

        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().relative().size_full().child(self.smooth.layer(&self.scroll)).child(
                    div()
                        .id("list")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .child(div().h(px(9000.)).w_full()),
                )
            }
        }

        /// One notch moves the list by its whole step, over several frames
        /// when animated and at once when not.
        #[gpui_kit::test]
        fn a_notch_arrives(cx: &mut TestAppContext) {
            for still in [false, true] {
                cx.update(|cx| cx.set_reduce_motion(still));
                let scroll = ScrollHandle::new();
                let host_scroll = scroll.clone();
                let (_, cx) = cx.add_window_view(|_, _| Host { scroll: host_scroll, smooth: Default::default() });
                cx.run_until_parked();
                cx.simulate_event(gpui_kit::ScrollEvent {
                    position: point(px(50.), px(50.)),
                    delta: ScrollDelta::Lines(point(0., -3.)),
                    modifiers: Modifiers::default(),
                    ..Default::default()
                });
                let first = f32::from(scroll.offset().y);
                for _ in 0..40 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    cx.update(|window, cx| {
                        window.refresh();
                        let _ = cx;
                    });
                    cx.run_until_parked();
                }
                let end = f32::from(scroll.offset().y);
                assert!(end < -20., "nothing scrolled: {end}");
                if still {
                    assert_eq!(first, end);
                } else {
                    assert!(first > end, "a jump: {first} {end}");
                }
            }
        }
    }
}
