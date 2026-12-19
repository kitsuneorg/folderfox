//! Pure transfer math: EWMA speed smoothing, ETA, and conflict resolution rules.

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictAction {
    Replace,
    Skip,
    KeepBoth,
}

/// Exponentially weighted moving average for smooth transfer speed & ETA.
#[derive(Clone, Debug)]
pub struct SpeedMeter {
    ewma_bps: f64,
    samples: u32,
}

impl Default for SpeedMeter {
    fn default() -> Self {
        Self { ewma_bps: 0.0, samples: 0 }
    }
}

impl SpeedMeter {
    /// Records `delta_bytes` transferred over `elapsed`.
    pub fn push(&mut self, delta_bytes: u64, elapsed: Duration) {
        let secs = elapsed.as_secs_f64();
        if secs <= 1e-4 {
            return;
        }
        let instant = delta_bytes as f64 / secs;
        if self.samples == 0 {
            self.ewma_bps = instant;
        } else {
            // Smooth enough to avoid jitter, fast enough to react within ~2 seconds.
            const ALPHA: f64 = 0.28;
            self.ewma_bps = ALPHA * instant + (1.0 - ALPHA) * self.ewma_bps;
        }
        self.samples = self.samples.saturating_add(1);
    }

    pub fn bytes_per_sec(&self) -> f64 {
        self.ewma_bps
    }

    pub fn eta(&self, remaining_bytes: u64) -> Option<Duration> {
        if self.ewma_bps < 1.0 || remaining_bytes == 0 {
            return None;
        }
        let secs = (remaining_bytes as f64 / self.ewma_bps).clamp(0.0, 365.0 * 86400.0);
        Some(Duration::from_secs_f64(secs))
    }
}

/// Computes a non-colliding numbered filename: `"photo.jpg"` -> `"photo (2).jpg"`.
pub fn numbered_name(name: &str, is_dir: bool, n: u32) -> String {
    if is_dir {
        return format!("{name} ({n})");
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 => {
            let (stem, ext) = name.split_at(dot);
            format!("{stem} ({n}){ext}")
        }
        _ => format!("{name} ({n})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_meter_and_eta() {
        let mut m = SpeedMeter::default();
        m.push(10_000_000, Duration::from_secs(1));
        assert!((m.bytes_per_sec() - 10_000_000.0).abs() < 1.0);
        let eta = m.eta(50_000_000).unwrap();
        assert_eq!(eta.as_secs(), 5);
    }

    #[test]
    fn numbered_names_preserve_ext_for_files_only() {
        assert_eq!(numbered_name("report.pdf", false, 2), "report (2).pdf");
        assert_eq!(numbered_name(".env", false, 2), ".env (2)");
        assert_eq!(numbered_name("v1.2", true, 3), "v1.2 (3)");
    }
}
