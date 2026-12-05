//! Mouse gestures: hold the right button in a file pane, draw a short path
//! and release. The recogniser is pure (no GPUI) so it can be unit-tested;
//! the pane feeds it pointer positions (`pane.rs`, `render_gesture`).
//!
//! A path is quantised into strokes U/D/L/R. The gesture becomes "live"
//! (trail drawn, context menu suppressed) once the pointer moved more than
//! `START_PX` from the press point; a new stroke starts when the direction
//! changes and the segment exceeds `SEGMENT_PX`. At most `MAX_STROKES`.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::i18n::tr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stroke {
    U,
    D,
    L,
    R,
}

impl Stroke {
    pub fn arrow(self) -> char {
        match self {
            Stroke::U => '↑',
            Stroke::D => '↓',
            Stroke::L => '←',
            Stroke::R => '→',
        }
    }
}

/// Movement (design px, scaled by the caller) after which a press is a gesture.
pub const START_PX: f32 = 12.;
/// Minimal length of one stroke (design px).
pub const SEGMENT_PX: f32 = 30.;
pub const MAX_STROKES: usize = 3;
/// The major axis must beat the minor one by this factor, else the move is
/// treated as a diagonal wobble and ignored.
const DOMINANCE: f32 = 1.5;

use Stroke::{D, L, R, U};

/// A gesture bound to a keymap action (`keymap::ActionDef::id`).
pub struct Def {
    pub strokes: &'static [Stroke],
    pub action: &'static str,
}

/// The single source for recognition, the hint label and the Settings text.
pub const TABLE: &[Def] = &[
    Def { strokes: &[L], action: "GoBack" },
    Def { strokes: &[R], action: "GoForward" },
    Def { strokes: &[U], action: "GoUp" },
    Def { strokes: &[D], action: "NewTab" },
    Def { strokes: &[D, R], action: "CloseTab" },
    Def { strokes: &[U, D], action: "Refresh" },
    Def { strokes: &[D, U], action: "ReopenTab" },
];

pub fn lookup(strokes: &[Stroke]) -> Option<&'static Def> {
    TABLE.iter().find(|d| d.strokes == strokes)
}

pub fn arrows(strokes: &[Stroke]) -> String {
    strokes.iter().map(|s| s.arrow()).collect()
}

/// Translated name of the gesture's action (the keymap label).
pub fn label(def: &Def) -> String {
    crate::keymap::actions()
        .into_iter()
        .find(|a| a.id == def.action)
        .map(|a| tr(a.label).to_string())
        .unwrap_or_else(|| def.action.to_string())
}

/// The action to dispatch for a gesture.
pub fn make_action(def: &Def) -> Option<Box<dyn gpui_kit::Action>> {
    crate::keymap::actions().into_iter().find(|a| a.id == def.action).map(|a| (a.make)())
}

/// Settings text listing every gesture, built from `TABLE`.
pub fn describe() -> String {
    let list: Vec<String> = TABLE.iter().map(|d| format!("{} {}", arrows(d.strokes), label(d))).collect();
    format!("{} {}", tr("Зажмите правую кнопку и ведите мышью:"), list.join(", "))
}

static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Turns pointer positions (window pixels as plain floats) into strokes.
#[derive(Clone, Debug)]
pub struct Recognizer {
    start: (f32, f32),
    anchor: (f32, f32),
    start_px: f32,
    segment_px: f32,
    strokes: Vec<Stroke>,
    live: bool,
}

impl Recognizer {
    /// `scale` multiplies the design-pixel thresholds.
    pub fn new(x: f32, y: f32, scale: f32) -> Self {
        Self {
            start: (x, y),
            anchor: (x, y),
            start_px: START_PX * scale,
            segment_px: SEGMENT_PX * scale,
            strokes: Vec::new(),
            live: false,
        }
    }

    pub fn is_live(&self) -> bool {
        self.live
    }

    pub fn strokes(&self) -> &[Stroke] {
        &self.strokes
    }

    pub fn feed(&mut self, x: f32, y: f32) {
        if !self.live {
            if (x - self.start.0).hypot(y - self.start.1) > self.start_px {
                self.live = true;
            } else {
                return;
            }
        }
        let (dx, dy) = (x - self.anchor.0, y - self.anchor.1);
        if dx.hypot(dy) < self.segment_px {
            return;
        }
        let (ax, ay) = (dx.abs(), dy.abs());
        let dir = if ax >= ay * DOMINANCE {
            if dx > 0. { R } else { L }
        } else if ay >= ax * DOMINANCE {
            if dy > 0. { D } else { U }
        } else {
            return;
        };
        if self.strokes.last() != Some(&dir) {
            if self.strokes.len() >= MAX_STROKES {
                return;
            }
            self.strokes.push(dir);
        }
        self.anchor = (x, y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn run(points: &[(f32, f32)]) -> Recognizer {
        let mut r = Recognizer::new(points[0].0, points[0].1, 1.);
        for &(x, y) in &points[1..] {
            r.feed(x, y);
        }
        r
    }

    #[test]
    fn small_movement_is_not_a_gesture() {
        let r = run(&[(100., 100.), (105., 103.), (111., 100.), (100., 106.)]);
        assert!(!r.is_live());
        assert!(r.strokes().is_empty());
    }

    #[test]
    fn past_threshold_is_live_even_without_a_stroke() {
        let r = run(&[(100., 100.), (115., 100.)]);
        assert!(r.is_live());
        assert!(r.strokes().is_empty());
    }

    #[test]
    fn single_strokes_in_all_directions() {
        assert_eq!(run(&[(100., 100.), (60., 100.)]).strokes(), &[L]);
        assert_eq!(run(&[(100., 100.), (140., 100.)]).strokes(), &[R]);
        assert_eq!(run(&[(100., 100.), (100., 60.)]).strokes(), &[U]);
        assert_eq!(run(&[(100., 100.), (100., 140.)]).strokes(), &[D]);
    }

    #[test]
    fn continuing_in_one_direction_is_one_stroke() {
        let r = run(&[(100., 100.), (100., 135.), (100., 170.), (102., 260.)]);
        assert_eq!(r.strokes(), &[D]);
    }

    #[test]
    fn direction_change_makes_a_new_stroke() {
        let r = run(&[(100., 100.), (100., 140.), (140., 142.)]);
        assert_eq!(r.strokes(), &[D, R]);
        let r = run(&[(100., 100.), (100., 60.), (100., 110.)]);
        assert_eq!(r.strokes(), &[U, D]);
    }

    #[test]
    fn short_reversal_is_jitter() {
        // 100 px down, then a 15 px wobble back up: still one stroke.
        let r = run(&[(100., 100.), (100., 200.), (100., 185.), (100., 200.)]);
        assert_eq!(r.strokes(), &[D]);
    }

    #[test]
    fn diagonal_wobble_is_ignored() {
        let r = run(&[(100., 100.), (125., 125.)]);
        assert!(r.is_live());
        assert!(r.strokes().is_empty());
    }

    #[test]
    fn at_most_three_strokes() {
        let r = run(&[(0., 0.), (50., 0.), (50., 50.), (0., 50.), (0., 0.)]);
        assert_eq!(r.strokes(), &[R, D, L]);
    }

    #[test]
    fn thresholds_scale() {
        let mut r = Recognizer::new(0., 0., 2.);
        r.feed(40., 0.);
        assert!(r.is_live());
        assert!(r.strokes().is_empty(), "40 px < 60 px segment at scale 2");
        r.feed(70., 0.);
        assert_eq!(r.strokes(), &[R]);
    }

    #[test]
    fn table_lookup() {
        assert_eq!(lookup(&[L]).map(|d| d.action), Some("GoBack"));
        assert_eq!(lookup(&[D, R]).map(|d| d.action), Some("CloseTab"));
        assert_eq!(lookup(&[D, U]).map(|d| d.action), Some("ReopenTab"));
    }

    #[test]
    fn unknown_sequences_have_no_action() {
        assert!(lookup(&[]).is_none());
        assert!(lookup(&[L, L]).is_none());
        assert!(lookup(&[U, U, U]).is_none());
        assert!(lookup(&[R, D, L]).is_none());
    }

    #[test]
    fn table_is_consistent() {
        let ids: Vec<&str> = crate::keymap::actions().iter().map(|a| a.id).collect();
        for (i, d) in TABLE.iter().enumerate() {
            assert!(!d.strokes.is_empty() && d.strokes.len() <= MAX_STROKES);
            assert!(ids.contains(&d.action), "unknown action {}", d.action);
            assert!(make_action(d).is_some());
            assert!(TABLE[..i].iter().all(|o| o.strokes != d.strokes), "duplicate gesture");
        }
    }

    #[test]
    fn describe_lists_every_gesture() {
        let text = describe();
        for d in TABLE {
            assert!(text.contains(&arrows(d.strokes)));
        }
    }
}
