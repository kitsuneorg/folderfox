//! Shared reactive application signals (`AppSignals`) observed by GPUI views
//! so `render()` stays pure and never polls globals/statics directly.

use gpui_kit::{App, AppContext as _, Entity, Global};

#[derive(Default)]
pub struct AppSignals {
    /// Bumped when `settings_schema::save_error()` changes.
    pub save_error_rev: u64,
    /// Bumped each time auto date grouping is turned off in settings so open
    /// panes drop their date groups outside `render()`.
    pub date_groups_epoch: u32,
    /// Bumped when active file operations change progress or state.
    pub ops_rev: u64,
}

struct GlobalSignals(Entity<AppSignals>);

impl Global for GlobalSignals {}

/// Returns the shared `AppSignals` entity, creating it lazily if not yet initialized.
pub fn entity(cx: &mut App) -> Entity<AppSignals> {
    if let Some(g) = cx.try_global::<GlobalSignals>() {
        return g.0.clone();
    }
    let e = cx.new(|_| AppSignals::default());
    cx.set_global(GlobalSignals(e.clone()));
    e
}

pub fn bump_date_groups_epoch(cx: &mut App) {
    let e = entity(cx);
    e.update(cx, |s, cx| {
        s.date_groups_epoch = s.date_groups_epoch.wrapping_add(1);
        cx.notify();
    });
}

pub fn bump_save_error(cx: &mut App) {
    let e = entity(cx);
    e.update(cx, |s, cx| {
        s.save_error_rev = s.save_error_rev.wrapping_add(1);
        cx.notify();
    });
}

pub fn bump_ops(cx: &mut App) {
    let e = entity(cx);
    e.update(cx, |s, cx| {
        s.ops_rev = s.ops_rev.wrapping_add(1);
        cx.notify();
    });
}
