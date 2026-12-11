//! Performance badge of `--features dev` builds, in the status bar: frames
//! per second, time spent building the window's element tree, `fs::list_dir`
//! calls per second and the memory in use. Counting is cheap and always on;
//! only the dev build shows it.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static LIST_DIRS: AtomicU64 = AtomicU64::new(0);

/// FOLDERFOX_PERF_SPIN: "pane" (the active pane asks for every frame, as row
/// hover does) or any other value (the whole window). Read once.
pub fn spin() -> Option<&'static str> {
    static SPIN: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    SPIN.get_or_init(|| std::env::var("FOLDERFOX_PERF_SPIN").ok()).as_deref()
}

fn log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("FOLDERFOX_PERF_LOG").is_some())
}

/// Called by `fs::list_dir`.
pub fn count_list_dir() {
    LIST_DIRS.fetch_add(1, Ordering::Relaxed);
}

#[derive(Default)]
struct State {
    /// Start of each frame of the last second.
    frames: VecDeque<Instant>,
    /// Element tree build time of the last frame, and the worst of the last second.
    build: Duration,
    worst: Duration,
    worst_at: Option<Instant>,
    /// list_dir calls per second, measured once a second.
    rate_mark: Option<(Instant, u64)>,
    rate: f64,
    /// Start of the frame being drawn (root render), until its paint ends.
    frame_start: Option<Instant>,
    /// Whole frame times (render + layout + paint) of the last second.
    frame_times: VecDeque<(Instant, Duration)>,
    /// Last FOLDERFOX_PERF_LOG line.
    logged: Option<Instant>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    /// Time per named part of the frame being drawn (`part`).
    static PARTS: RefCell<Vec<(&'static str, Duration)>> = const { RefCell::new(Vec::new()) };
    /// Parts of the last finished frame.
    static LAST_PARTS: RefCell<Vec<(&'static str, Duration)>> = const { RefCell::new(Vec::new()) };
}

/// Times a named part of the frame (render of a view, building rows...)
/// until the guard drops; the log line lists them per frame.
pub fn part(name: &'static str) -> PartGuard {
    PartGuard(name, Instant::now())
}

pub struct PartGuard(&'static str, Instant);

impl Drop for PartGuard {
    fn drop(&mut self) {
        let took = self.1.elapsed();
        PARTS.with_borrow_mut(|p| match p.iter_mut().find(|(n, _)| *n == self.0) {
            Some((_, d)) => *d += took,
            None => p.push((self.0, took)),
        });
    }
}

/// Marks the start of a frame (the window's render); the returned guard
/// records how long building the element tree took.
pub fn frame() -> FrameGuard {
    let now = Instant::now();
    STATE.with_borrow_mut(|s| {
        s.frame_start = Some(now);
        s.frames.push_back(now);
        while s.frames.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(1)) {
            s.frames.pop_front();
        }
        let calls = LIST_DIRS.load(Ordering::Relaxed);
        match s.rate_mark {
            Some((at, n)) if now.duration_since(at) >= Duration::from_secs(1) => {
                s.rate = (calls - n) as f64 / now.duration_since(at).as_secs_f64();
                s.rate_mark = Some((now, calls));
            }
            None => s.rate_mark = Some((now, calls)),
            _ => {}
        }
    });
    FrameGuard(now)
}

pub struct FrameGuard(Instant);

/// Called from the paint of the window's last element: the frame is done.
pub fn painted() {
    let now = Instant::now();
    STATE.with_borrow_mut(|s| {
        let Some(start) = s.frame_start.take() else { return };
        let frame_dur = now - start;
        crate::ui_stall::record("frame", frame_dur);
        let parts = PARTS.with_borrow_mut(std::mem::take);
        LAST_PARTS.with_borrow_mut(|l| *l = parts);
        s.frame_times.push_back((now, frame_dur));
        while s.frame_times.front().is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_secs(1)) {
            s.frame_times.pop_front();
        }
        if log_enabled() && s.logged.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            s.logged = Some(now);
            let (avg, max) = frame_stats(s);
            let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
            eprintln!(
                "[perf] {unix:.1} frames {} · frame avg {:.2} ms max {:.2} ms · tree {:.2} ms · list_dir {:.0}/s",
                s.frame_times.len(),
                avg,
                max,
                s.build.as_secs_f64() * 1000.0,
                s.rate
            );
            LAST_PARTS.with_borrow(|l| {
                let text: Vec<String> =
                    l.iter().map(|(n, d)| format!("{n} {:.2}", d.as_secs_f64() * 1000.0)).collect();
                eprintln!("[perf-parts] {}", text.join(" · "));
            });
        }
    });
}

/// Average and worst whole-frame time of the last second, in ms.
fn frame_stats(s: &State) -> (f64, f64) {
    if s.frame_times.is_empty() {
        return (0.0, 0.0);
    }
    let ms: Vec<f64> = s.frame_times.iter().map(|(_, d)| d.as_secs_f64() * 1000.0).collect();
    (ms.iter().sum::<f64>() / ms.len() as f64, ms.iter().cloned().fold(0.0, f64::max))
}

impl Drop for FrameGuard {
    fn drop(&mut self) {
        let took = self.0.elapsed();
        STATE.with_borrow_mut(|s| {
            s.build = took;
            let stale = s.worst_at.is_none_or(|t| t.elapsed() > Duration::from_secs(1));
            if stale || took > s.worst {
                s.worst = took;
                s.worst_at = Some(Instant::now());
            }
        });
    }
}

/// "60 к/с · кадр 3.1 мс (макс 6.0) · дерево 0.4 мс · list_dir 3/с · 180 МБ".
/// The frame time is render + layout + paint: under 5 ms means 200+ fps.
pub fn badge() -> String {
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    STATE.with_borrow(|s| {
        let (avg, max) = frame_stats(s);
        let mut text = crate::i18n::trf(
            "{} к/с · кадр {} мс (макс {}) · дерево {} мс · list_dir {}/с",
            &[
                &s.frames.len() as &dyn std::fmt::Display,
                &format!("{avg:.1}"),
                &format!("{max:.1}"),
                &format!("{:.1}", ms(s.build)),
                &format!("{:.0}", s.rate),
            ],
        );
        if let Some(bytes) = memory() {
            text.push_str(&format!(" · {}", crate::fs::format_size(bytes)));
        }
        let (stalls, worst_ms) = crate::ui_stall::stats();
        if stalls > 0 {
            text.push_str(&crate::i18n::trf(" · лаги {} ({} мс)", &[&stalls as &dyn std::fmt::Display, &format!("{worst_ms:.0}")]));
        }
        text
    })
}

/// Resident memory of the process.
#[cfg(target_os = "linux")]
fn memory() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    Some(pages * page.max(4096) as u64)
}

#[cfg(windows)]
fn memory() -> Option<u64> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS::default();
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size) }.ok()?;
    Some(c.WorkingSetSize as u64)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn memory() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn counts_frames_and_calls() {
        count_list_dir();
        drop(frame());
        drop(frame());
        let text = badge();
        assert!(text.starts_with("2 к/с"), "{text}");
        #[cfg(target_os = "linux")]
        assert!(memory().is_some_and(|m| m > 0));
    }
}
