//! Receive-side session bookkeeping: size limits, idle expiry, cleanup of
//! partial files and PIN brute-force throttling. Pure logic, no sockets, so it
//! can be unit-tested.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::proto::FileMeta;

/// Free-space probe: bytes available on the volume that holds the path.
pub type FreeSpaceFn = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// Receive limits.
#[derive(Clone)]
pub struct Limits {
    /// Largest total size a single session may declare.
    pub max_session_bytes: u64,
    /// Most files in one session.
    pub max_files: usize,
    /// Sessions idle for longer than this are dropped and their partial files deleted.
    pub session_idle: Duration,
    /// Most simultaneously open sessions.
    pub max_sessions: usize,
    /// Optional free-space check run before accepting.
    pub free_space: Option<FreeSpaceFn>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_session_bytes: 16 << 30,
            max_files: 10_000,
            session_idle: Duration::from_secs(600),
            max_sessions: 4,
            free_space: None,
        }
    }
}

/// Why an offer was refused before the user was even asked.
#[derive(Debug, PartialEq, Eq)]
pub enum OfferError {
    Empty,
    TooManyFiles,
    TooLarge,
}

/// Validates the declared files and returns their total size.
pub fn check_offer<'a>(files: impl IntoIterator<Item = &'a FileMeta>, limits: &Limits) -> Result<u64, OfferError> {
    let mut total = 0u64;
    let mut n = 0usize;
    for f in files {
        n += 1;
        if n > limits.max_files {
            return Err(OfferError::TooManyFiles);
        }
        total = total.checked_add(f.size).ok_or(OfferError::TooLarge)?;
        if total > limits.max_session_bytes {
            return Err(OfferError::TooLarge);
        }
    }
    if n == 0 {
        return Err(OfferError::Empty);
    }
    Ok(total)
}

/// True when the destination volume has room for `needed` bytes (unknown space passes).
pub fn has_room(limits: &Limits, dest: &Path, needed: u64) -> bool {
    match limits.free_space.as_ref().and_then(|f| f(dest)) {
        Some(free) => free >= needed,
        None => true,
    }
}

pub struct ActiveSession {
    pub dest_dir: PathBuf,
    /// `file_id -> (FileMeta, token)`
    pub files: HashMap<String, (FileMeta, String)>,
    pub cancelled: AtomicBool,
    last_activity: Mutex<Instant>,
    partials: Mutex<HashSet<PathBuf>>,
    done: Mutex<HashSet<String>>,
}

impl ActiveSession {
    pub fn new(dest_dir: PathBuf, files: HashMap<String, (FileMeta, String)>, now: Instant) -> Self {
        Self {
            dest_dir,
            files,
            cancelled: AtomicBool::new(false),
            last_activity: Mutex::new(now),
            partials: Mutex::new(HashSet::new()),
            done: Mutex::new(HashSet::new()),
        }
    }

    pub fn touch(&self) {
        *self.last_activity.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn idle_for(&self, now: Instant) -> Duration {
        let last = *self.last_activity.lock().unwrap_or_else(|e| e.into_inner());
        now.saturating_duration_since(last)
    }

    pub fn register_partial(&self, p: PathBuf) {
        self.partials.lock().unwrap_or_else(|e| e.into_inner()).insert(p);
    }

    pub fn forget_partial(&self, p: &Path) {
        self.partials.lock().unwrap_or_else(|e| e.into_inner()).remove(p);
    }

    /// Marks a file as fully received; false if it was already received.
    pub fn mark_done(&self, file_id: &str) -> bool {
        self.done.lock().unwrap_or_else(|e| e.into_inner()).insert(file_id.to_string())
    }

    pub fn is_done(&self, file_id: &str) -> bool {
        self.done.lock().unwrap_or_else(|e| e.into_inner()).contains(file_id)
    }

    pub fn all_done(&self) -> bool {
        self.done.lock().unwrap_or_else(|e| e.into_inner()).len() >= self.files.len()
    }

    /// Stops in-flight uploads and deletes every partial file.
    pub fn abort(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        let parts: Vec<PathBuf> = self.partials.lock().unwrap_or_else(|e| e.into_inner()).drain().collect();
        for p in parts {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Open sessions by id.
#[derive(Default)]
pub struct SessionStore {
    map: Mutex<HashMap<String, Arc<ActiveSession>>>,
}

impl SessionStore {
    pub fn len(&self) -> usize {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn insert(&self, id: String, s: Arc<ActiveSession>) {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).insert(id, s);
    }

    /// Looks a session up and refreshes its idle timer.
    pub fn get(&self, id: &str) -> Option<Arc<ActiveSession>> {
        let s = self.map.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned();
        if let Some(s) = &s {
            s.touch();
        }
        s
    }

    /// Removes a session without touching its files (it finished normally).
    pub fn finish(&self, id: &str) {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    }

    /// Removes a session, aborts its transfers and deletes its partial files.
    pub fn cancel(&self, id: &str) {
        let s = self.map.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        if let Some(s) = s {
            s.abort();
        }
    }

    /// Drops sessions idle for longer than `idle` as of `now`; returns how many.
    pub fn expire(&self, now: Instant, idle: Duration) -> usize {
        let dead: Vec<Arc<ActiveSession>> = {
            let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
            let ids: Vec<String> = map
                .iter()
                .filter(|(_, s)| s.idle_for(now) > idle)
                .map(|(k, _)| k.clone())
                .collect();
            ids.iter().filter_map(|id| map.remove(id)).collect()
        };
        for s in &dead {
            s.abort();
        }
        dead.len()
    }
}

#[derive(Debug)]
pub enum CopyError {
    /// `Content-Length` is larger than the size declared for the file.
    TooLarge,
    /// The stream ended before `len` bytes arrived.
    Incomplete,
    Cancelled,
    Io(io::Error),
}

/// Copies exactly `len` bytes from `r` to `w`, refusing up front when `len`
/// exceeds `declared`. Never reads past `len`. `tick(done)` is called after
/// every chunk and may abort by returning false.
pub fn copy_limited<R: Read, W: Write>(
    r: &mut R,
    w: &mut W,
    len: u64,
    declared: u64,
    mut tick: impl FnMut(u64) -> bool,
) -> Result<u64, CopyError> {
    if len > declared {
        return Err(CopyError::TooLarge);
    }
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    while done < len {
        let want = (len - done).min(buf.len() as u64) as usize;
        let n = r.read(&mut buf[..want]).map_err(CopyError::Io)?;
        if n == 0 {
            return Err(CopyError::Incomplete);
        }
        w.write_all(&buf[..n]).map_err(CopyError::Io)?;
        done += n as u64;
        if !tick(done) {
            return Err(CopyError::Cancelled);
        }
    }
    Ok(done)
}

/// Throttles PIN guessing: after `MAX_FAILS` wrong PINs from one address
/// within `WINDOW` further attempts are refused until the window passes.
#[derive(Default)]
pub struct PinGuard {
    fails: Mutex<HashMap<IpAddr, (u32, Instant)>>,
}

impl PinGuard {
    pub const MAX_FAILS: u32 = 5;
    pub const WINDOW: Duration = Duration::from_secs(300);

    pub fn blocked(&self, ip: IpAddr, now: Instant) -> bool {
        let mut m = self.fails.lock().unwrap_or_else(|e| e.into_inner());
        match m.get(&ip) {
            Some((n, since)) if now.saturating_duration_since(*since) <= Self::WINDOW => *n >= Self::MAX_FAILS,
            Some(_) => {
                m.remove(&ip);
                false
            }
            None => false,
        }
    }

    pub fn record_fail(&self, ip: IpAddr, now: Instant) {
        let mut m = self.fails.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() > 1024 {
            m.retain(|_, (_, since)| now.saturating_duration_since(*since) <= Self::WINDOW);
        }
        let e = m.entry(ip).or_insert((0, now));
        if now.saturating_duration_since(e.1) > Self::WINDOW {
            *e = (0, now);
        }
        e.0 += 1;
    }

    pub fn record_ok(&self, ip: IpAddr) {
        self.fails.lock().unwrap_or_else(|e| e.into_inner()).remove(&ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn meta(id: &str, size: u64) -> FileMeta {
        FileMeta {
            id: id.into(),
            file_name: format!("{id}.bin"),
            size,
            file_type: "application/octet-stream".into(),
            sha256: None,
            preview: None,
        }
    }

    #[test]
    fn oversize_upload_is_rejected() {
        let mut src = Cursor::new(vec![1u8; 100]);
        let mut out = Vec::new();
        // Content-Length larger than the declared size: refused, nothing written or read.
        let r = copy_limited(&mut src, &mut out, 100, 50, |_| true);
        assert!(matches!(r, Err(CopyError::TooLarge)));
        assert!(out.is_empty());
        assert_eq!(src.position(), 0);
        // A body longer than Content-Length is never read past it.
        let mut src = Cursor::new(vec![1u8; 100]);
        let r = copy_limited(&mut src, &mut out, 40, 50, |_| true).unwrap();
        assert_eq!(r, 40);
        assert_eq!(src.position(), 40);
        // A short body is an error, not a silent truncation.
        let mut src = Cursor::new(vec![1u8; 10]);
        let r = copy_limited(&mut src, &mut Vec::new(), 40, 50, |_| true);
        assert!(matches!(r, Err(CopyError::Incomplete)));
    }

    #[test]
    fn session_total_is_capped() {
        let limits = Limits { max_session_bytes: 100, ..Limits::default() };
        assert_eq!(check_offer(&[meta("a", 60), meta("b", 40)], &limits), Ok(100));
        assert_eq!(check_offer(&[meta("a", 60), meta("b", 41)], &limits), Err(OfferError::TooLarge));
        assert_eq!(check_offer(&[meta("a", u64::MAX), meta("b", 2)], &limits), Err(OfferError::TooLarge));
        assert_eq!(check_offer(&[] as &[FileMeta], &limits), Err(OfferError::Empty));
        let free = Limits { free_space: Some(Arc::new(|_| Some(10))), ..Limits::default() };
        assert!(!has_room(&free, Path::new("."), 11));
        assert!(has_room(&free, Path::new("."), 10));
    }

    #[test]
    fn idle_sessions_expire_and_partials_are_deleted() {
        let dir = std::env::temp_dir().join(format!("folderfox-ls-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join(".x.localsend-part");
        std::fs::write(&part, b"partial").unwrap();

        let store = SessionStore::default();
        let t0 = Instant::now();
        let s = Arc::new(ActiveSession::new(dir.clone(), HashMap::new(), t0));
        s.register_partial(part.clone());
        store.insert("s1".into(), s.clone());

        let idle = Duration::from_secs(600);
        // Still fresh.
        assert_eq!(store.expire(t0 + Duration::from_secs(599), idle), 0);
        assert_eq!(store.len(), 1);
        assert!(part.exists());
        // Past the idle limit.
        assert_eq!(store.expire(t0 + Duration::from_secs(601), idle), 1);
        assert!(store.is_empty());
        assert!(!part.exists());
        assert!(s.cancelled.load(Ordering::Relaxed));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pin_guard_blocks_after_repeated_failures() {
        let g = PinGuard::default();
        let ip: IpAddr = "192.0.2.9".parse().unwrap();
        let t = Instant::now();
        for _ in 0..PinGuard::MAX_FAILS {
            assert!(!g.blocked(ip, t));
            g.record_fail(ip, t);
        }
        assert!(g.blocked(ip, t));
        assert!(!g.blocked(ip, t + PinGuard::WINDOW + Duration::from_secs(1)));
    }
}
