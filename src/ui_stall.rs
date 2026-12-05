//! UI-thread stall detector.
//!
//! Records every frame or UI tick that stalls longer than a threshold (default
//! 50 ms, configurable via `FOLDERFOX_TRACE_STALL=<ms>`). Lightweight atomics keep
//! overhead near zero; when tracing is enabled, stalls are appended to
//! `<config>/stall.log` and echoed to stderr.

use std::io::Write as _;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static WORST_STALL_US: AtomicU64 = AtomicU64::new(0);
static STALL_COUNT: AtomicU64 = AtomicU64::new(0);

fn threshold_ms() -> Option<u64> {
    static THRESH: OnceLock<Option<u64>> = OnceLock::new();
    *THRESH.get_or_init(|| {
        let v = std::env::var("FOLDERFOX_TRACE_STALL").ok()?;
        let t = v.trim();
        if t.is_empty() || t == "0" || t.eq_ignore_ascii_case("false") {
            return None;
        }
        Some(t.parse::<u64>().ok().filter(|&m| m >= 5).unwrap_or(50))
    })
}

/// Records the duration of a completed UI frame/callback.
pub fn record(label: &str, took: Duration) {
    let us = took.as_micros().min(u64::MAX as u128) as u64;
    if us >= 50_000 {
        STALL_COUNT.fetch_add(1, Ordering::Relaxed);
        WORST_STALL_US.fetch_max(us, Ordering::Relaxed);
    }
    let Some(limit_ms) = threshold_ms() else {
        return;
    };
    if took < Duration::from_millis(limit_ms) {
        return;
    }
    let ms = took.as_secs_f64() * 1000.0;
    let line = format!("[ui_stall] {label}: {ms:.1} ms (limit {limit_ms} ms)\n");
    eprint!("{line}");
    if let Some(dir) = crate::util::config_dir() {
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("stall.log"))
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// Returns `(stall_count, worst_stall_ms)` observed so far.
pub fn stats() -> (u64, f64) {
    (
        STALL_COUNT.load(Ordering::Relaxed),
        WORST_STALL_US.load(Ordering::Relaxed) as f64 / 1000.0,
    )
}

/// RAII scope guard that reports a UI stall if dropped after exceeding the limit.
#[allow(dead_code)]
pub struct StallGuard {
    label: &'static str,
    start: Instant,
}

impl StallGuard {
    #[allow(dead_code)]
    pub fn new(label: &'static str) -> Self {
        Self { label, start: Instant::now() }
    }
}

impl Drop for StallGuard {
    fn drop(&mut self) {
        record(self.label, self.start.elapsed());
    }
}
