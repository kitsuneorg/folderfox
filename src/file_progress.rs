//! Per-file inline progress & completion badge registry for tiles and rows.
//!
//! Tracks active copy/move/cloud/convert progress per destination path and keeps
//! a brief green completion checkmark (4 s) after an operation finishes.
//! Uses a fast atomic flag so idle renders pay zero lock overhead.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::{Icon, Theme};
use gpui_kit::*;

use crate::ui::s;

const DONE_TTL: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FileProgressBadge {
    /// Operation in progress (`0.0..=1.0`; `< 0.0` means indeterminate).
    Working(f32),
    /// Recently completed (shows a green checkmark briefly).
    Done,
}

enum Entry {
    Active { fraction: f32, updated: Instant },
    Done { finished: Instant },
}

static HAS_ANY: AtomicBool = AtomicBool::new(false);

fn store() -> &'static RwLock<HashMap<PathBuf, Entry>> {
    static MAP: OnceLock<RwLock<HashMap<PathBuf, Entry>>> = OnceLock::new();
    MAP.get_or_init(|| RwLock::new(HashMap::new()))
}

fn key_of(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.to_string_lossy().to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// Records active progress (`0.0..=1.0`, or `-1.0` for indeterminate) for `path`.
pub fn set_active(path: &Path, fraction: f32) {
    let mut map = store().write().unwrap_or_else(|e| e.into_inner());
    map.insert(
        key_of(path),
        Entry::Active {
            fraction: if fraction < 0.0 { -1.0 } else { fraction.clamp(0.0, 1.0) },
            updated: Instant::now(),
        },
    );
    HAS_ANY.store(true, Ordering::Release);
}

/// Marks `path` as completed; displays a green checkmark for [`DONE_TTL`].
pub fn mark_done(path: &Path) {
    let mut map = store().write().unwrap_or_else(|e| e.into_inner());
    map.insert(key_of(path), Entry::Done { finished: Instant::now() });
    HAS_ANY.store(true, Ordering::Release);
}

/// Removes any progress badge for `path`.
pub fn clear(path: &Path) {
    if !HAS_ANY.load(Ordering::Acquire) {
        return;
    }
    let mut map = store().write().unwrap_or_else(|e| e.into_inner());
    map.remove(&key_of(path));
    if map.is_empty() {
        HAS_ANY.store(false, Ordering::Release);
    }
}

/// Fast-path check before looking up individual rows/tiles.
pub fn has_any() -> bool {
    HAS_ANY.load(Ordering::Acquire)
}

/// Returns the current badge for `path`, if any.
pub fn state_of(path: &Path) -> Option<FileProgressBadge> {
    if !HAS_ANY.load(Ordering::Acquire) {
        return None;
    }
    let now = Instant::now();
    let map = store().read().unwrap_or_else(|e| e.into_inner());
    let entry = map.get(&key_of(path))?;
    match *entry {
        Entry::Active { fraction, updated } => {
            if now.duration_since(updated) > Duration::from_secs(120) {
                None
            } else {
                Some(FileProgressBadge::Working(fraction))
            }
        }
        Entry::Done { finished } => {
            if now.duration_since(finished) > DONE_TTL {
                None
            } else {
                Some(FileProgressBadge::Done)
            }
        }
    }
}

/// Drops expired completion badges so memory stays bounded.
pub fn prune_expired() {
    if !HAS_ANY.load(Ordering::Acquire) {
        return;
    }
    let now = Instant::now();
    let mut map = store().write().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, v| match *v {
        Entry::Active { updated, .. } => now.duration_since(updated) <= Duration::from_secs(120),
        Entry::Done { finished } => now.duration_since(finished) <= DONE_TTL,
    });
    if map.is_empty() {
        HAS_ANY.store(false, Ordering::Release);
    }
}

/// Renders a compact inline progress pill / green completion checkmark for a tile or row.
pub fn badge_element(state: FileProgressBadge, theme: &Theme) -> Div {
    match state {
        FileProgressBadge::Working(frac) => {
            let pct = if frac < 0.0 {
                "…".to_string()
            } else {
                format!("{}%", (frac * 100.0).round() as u8)
            };
            div()
                .flex()
                .items_center()
                .gap(s(4.))
                .px(s(6.))
                .py(s(2.))
                .rounded_full()
                .bg(theme.primary.opacity(0.16))
                .border_1()
                .border_color(theme.primary.opacity(0.45))
                .text_size(s(10.))
                .text_color(theme.foreground)
                .child(Icon::new(Lucide::LoaderCircle).size(s(11.)).text_color(theme.primary))
                .child(pct)
        }
        FileProgressBadge::Done => div()
            .flex()
            .items_center()
            .justify_center()
            .w(s(18.))
            .h(s(18.))
            .rounded_full()
            .bg(theme.success.opacity(0.20))
            .border_1()
            .border_color(theme.success.opacity(0.6))
            .child(Icon::new(Lucide::Check).size(s(11.)).text_color(theme.success)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn lifecycle_active_done_clear() {
        let p = PathBuf::from("/tmp/folderfox-progress-unit-test.bin");
        clear(&p);
        assert_eq!(state_of(&p), None);
        set_active(&p, 0.42);
        assert_eq!(state_of(&p), Some(FileProgressBadge::Working(0.42)));
        mark_done(&p);
        assert_eq!(state_of(&p), Some(FileProgressBadge::Done));
        clear(&p);
        assert_eq!(state_of(&p), None);
    }
}
