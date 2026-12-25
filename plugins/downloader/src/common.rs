//! Small things every part of the downloader needs.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[allow(deprecated)] // ring is required to keep aws-lc-rs out of the build
pub fn ensure_tls_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

static RUSSIAN: AtomicBool = AtomicBool::new(false);

pub fn set_language(code: &str) {
    RUSSIAN.store(code == "ru", Ordering::Relaxed);
}

/// The text in the language of FolderFox.
pub fn t(en: &'static str, ru: &'static str) -> &'static str {
    if RUSSIAN.load(Ordering::Relaxed) { ru } else { en }
}

/// Pause and cancel of one job.
#[derive(Default)]
pub struct Ctl {
    pub pause: AtomicBool,
    pub cancel: AtomicBool,
}

impl Ctl {
    pub fn stop(&self) -> Option<Stop> {
        if self.cancel.load(Ordering::Relaxed) {
            Some(Stop::Cancelled)
        } else if self.pause.load(Ordering::Relaxed) {
            Some(Stop::Paused)
        } else {
            None
        }
    }

    /// Sleeps unless stopped meanwhile.
    pub fn sleep(&self, time: Duration) -> Result<(), Stop> {
        let until = Instant::now() + time;
        loop {
            if let Some(stop) = self.stop() {
                return Err(stop);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
    }
}

/// Why a job ended early.
#[derive(Clone, Debug, PartialEq)]
pub enum Stop {
    Cancelled,
    Paused,
    Failed(String),
}

impl From<std::io::Error> for Stop {
    fn from(e: std::io::Error) -> Self {
        Stop::Failed(e.to_string())
    }
}

pub fn failed<T>(text: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Failed(text.into()))
}

/// Progress of a running job.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    /// Empty = as before.
    pub title: String,
    pub done: u64,
    pub total: u64,
    pub note: String,
    /// All is here, only others still take from it: does not hold up the
    /// next download.
    pub sharing: bool,
    /// Bytes per second.
    pub rate: u64,
    /// Connections that work.
    pub links: u32,
    /// Percent got of each part of the file.
    pub map: Vec<u8>,
    /// Active downloadable media file path (e.g. largest video in a torrent) once on disk.
    pub file: Option<PathBuf>,
    /// True only when `file` is a verified local video safe to play while downloading.
    pub streamable: bool,
}

pub type Report<'a> = &'a (dyn Fn(Progress) + Sync);

/// Shared speed limit in bytes per second; 0 = none.
#[derive(Default)]
pub struct Limit {
    pub rate: AtomicU64,
    /// When the bytes taken so far are paid for.
    paid: Mutex<Option<Instant>>,
}

impl Limit {
    /// Time to wait after taking `n` bytes.
    pub fn take(&self, n: usize) -> Duration {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return Duration::ZERO;
        }
        let now = Instant::now();
        let mut paid = lock(&self.paid);
        let from = paid.filter(|p| *p > now).unwrap_or(now);
        let until = from + Duration::from_secs_f64(n as f64 / rate as f64);
        *paid = Some(until);
        until - now
    }
}

pub fn size(bytes: u64) -> String {
    let units = if RUSSIAN.load(Ordering::Relaxed) { ["Б", "КБ", "МБ", "ГБ"] } else { ["B", "KB", "MB", "GB"] };
    let (mut v, mut u) = (bytes as f64, 0);
    while v >= 1024. && u < 3 {
        v /= 1024.;
        u += 1;
    }
    if u == 0 || v >= 100. { format!("{v:.0} {}", units[u]) } else { format!("{v:.1} {}", units[u]) }
}

/// "3.2 MB/s · 1:20 left".
pub fn speed_note(speed: f64, left: u64) -> String {
    if speed < 1. {
        return String::new();
    }
    let mut out = format!("{}/{}", size(speed as u64), t("s", "с"));
    if left > 0 {
        let secs = (left as f64 / speed) as u64;
        let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
        let time = if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") };
        out += &format!(" · {} {time}", t("left", "осталось"));
    }
    out
}

const BAD_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1",
    "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// A file name every system takes, made of what a server calls the file.
pub fn safe_name(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut out: String = name
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) || ('\u{202a}'..='\u{202e}').contains(&c) { '_' } else { c })
        .collect();
    while out.len() > 200 {
        // Shortens the stem, keeps the extension.
        let dot = out.rfind('.').filter(|d| out.len() - d <= 16).unwrap_or(out.len());
        let Some((at, _)) = out[..dot].char_indices().next_back() else { break };
        out.remove(at);
    }
    let trimmed = out.trim().trim_end_matches(['.', ' ']).trim_start_matches('.').to_string();
    let stem = trimmed.split('.').next().unwrap_or("").to_uppercase();
    if trimmed.is_empty() {
        "download".into()
    } else if BAD_NAMES.contains(&stem.as_str()) {
        format!("_{trimmed}")
    } else {
        trimmed
    }
}

/// `dir/name`, or "name (1)" and so on when it is taken.
pub fn free_path(dir: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let path = dir.join(name);
    if !taken(&path) {
        return path;
    }
    let (stem, ext) = match name.rfind('.').filter(|d| *d > 0) {
        Some(d) => name.split_at(d),
        None => (name, ""),
    };
    (1..).map(|i| dir.join(format!("{stem} ({i}){ext}"))).find(|p| !taken(p)).unwrap_or(path)
}

/// Writes through a temporary file; only the owner may read it.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let written = opts.open(&tmp)?.write_all(data).and_then(|_| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

pub fn unpercent(text: &str) -> String {
    let b = text.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| text.get(i + 1..i + 3)).flatten();
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Lowercase host of a link, without "www." and the port.
pub fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or("", |(_, r)| r);
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("").split(':').next().unwrap_or("").to_lowercase();
    host.strip_prefix("www.").unwrap_or(&host).to_string()
}

/// `host` is `site` or lies under it.
pub fn on_site(host: &str, site: &str) -> bool {
    host == site || host.strip_suffix(site).is_some_and(|h| h.ends_with('.'))
}

/// Links this plugin takes.
pub fn is_link(url: &str) -> bool {
    let lower: String = url.chars().take(8).collect::<String>().to_ascii_lowercase();
    url.len() <= 16 * 1024
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
        && (["http://", "https://", "ftp://"].iter().any(|s| lower.starts_with(s)) && !host(url).is_empty()
            || lower.starts_with("magnet:?"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_made_safe() {
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("a:b?.txt"), "a_b_.txt");
        assert_eq!(safe_name("con.txt"), "_con.txt");
        assert_eq!(safe_name("..."), "download");
        assert_eq!(safe_name(".bashrc"), "bashrc");
        assert_eq!(safe_name("photo\u{202e}gpj.exe"), "photo_gpj.exe");
        let long = safe_name(&format!("{}.mp4", "я".repeat(300)));
        assert!(long.len() <= 200 && long.ends_with("я.mp4"));
    }

    #[test]
    fn hosts_and_links() {
        assert_eq!(host("https://user:pw@WWW.Example.com:8080/a?b"), "example.com");
        assert!(on_site("m.youtube.com", "youtube.com") && !on_site("notyoutube.com", "youtube.com"));
        assert!(is_link("https://a.example/x") && is_link("magnet:?xt=urn:btih:0"));
        for bad in ["file:///etc/passwd", "https://", "javascript:1", "https://a b", "--exec", "привет"] {
            assert!(!is_link(bad), "{bad}");
        }
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let taken = |p: &Path| p.ends_with("a.zip") || p.ends_with("a (1).zip");
        assert_eq!(free_path(Path::new("/d"), "a.zip", taken), Path::new("/d/a (2).zip"));
        assert_eq!(free_path(Path::new("/d"), "b", taken), Path::new("/d/b"));
    }

    #[test]
    fn the_limit_adds_up() {
        let l = Limit::default();
        assert_eq!(l.take(1000), Duration::ZERO);
        l.rate.store(1000, Ordering::Relaxed);
        l.take(500);
        assert!(l.take(500) > Duration::from_millis(900));
    }

    #[test]
    fn percent_signs() {
        assert_eq!(unpercent("%D1%84%20x%zz%"), "ф x%zz%");
    }
}
