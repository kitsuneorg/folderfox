//! Client for the out-of-process `folderfox-preview-worker` (`FEN-011`).
//!
//! Launches the worker lazily from the trusted sibling binary next to `folderfox`
//! (never from CWD or `PATH`), performs `Hello`/`HelloAck`, enforces
//! `(generation, request_id)` matching, binds child lifetime to the parent
//! process (Windows Job Object `KILL_ON_JOB_CLOSE`), and kills the child on `Drop`.
//!
//! Robustness model:
//! * Two independent worker slots: `RENDER` (preview pane, heavy work) and
//!   `META` (details columns / properties, light work). A hung render never
//!   blocks metadata.
//! * Every call has a deadline enforced by a watchdog thread that kills the
//!   worker process; the blocked pipe I/O then fails and the slot respawns lazily.
//! * After a crash or timeout the slot refuses to respawn for a growing delay
//!   (1 s doubling up to 30 s, reset on success), and the offending path is
//!   refused for the rest of the session.
//! * Calls carrying a generation are dropped as `Stale` when a newer generation
//!   was requested on the same slot before the call started.
//!
//! All entry points block the calling thread (up to the deadline), so they must
//! be called from background threads only.

use std::collections::HashMap;
use std::fmt;
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use folderfox_preview_protocol::{
    AudioMeta, CodeSpan, ErrorCode, MAX_PDF_TEXT_BYTES, MAX_PDF_TEXT_V2_BYTES, NativePath, PROTOCOL_MAJOR,
    PROTOCOL_MINOR, PeMeta, Request, Response, SheetData, SheetResult, checked_rgba_len, read_frame,
    validate_pdf_text_v2, write_frame,
};

pub type BgraWithInfo = ((u32, u32, Vec<u8>), Vec<(String, String)>);
/// Decoded modern photo from the isolated worker: `(width, height, bgra, info)`.
pub type WorkerBgra = (u32, u32, Vec<u8>, Vec<(String, String)>);

/// Deadline for cheap calls (page count, cache clear).
const LIGHT_TIMEOUT: Duration = Duration::from_secs(3);
/// Deadline for render / tessellate / open calls.
const HEAVY_TIMEOUT: Duration = Duration::from_secs(20);
/// 100 megapixels of 16-bit samples in three planes.
const MAX_AV1_BYTES: u64 = 600_000_020;
/// Deadline for spawn + `Hello`/`HelloAck`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const BACKOFF_BASE: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);

enum CallError {
    /// Worker replied with a clean domain error (still alive and synced).
    Domain(ErrorCode, String),
    /// Worker lacks the requested capability (or could not provide it).
    Unavailable(String),
    /// Pipe / framing / protocol / crash error (must respawn worker).
    Transport(String),
}

/// Why spawning the isolated worker failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnError {
    /// The worker binary is absent (no trusted sibling, or the OS reports
    /// `NotFound` on spawn): callers may use the legacy in-process reader.
    Unavailable(String),
    /// The binary exists but failed to start or handshake (protocol/version
    /// mismatch, timeout, EOF before `HelloAck`): never fall back in-process.
    Failed(String),
}

enum CallFailure {
    Timeout,
    Stale,
    Poisoned,
    Backoff(Duration),
    SpawnFailed(String),
    Unavailable(String),
    Domain(ErrorCode, String),
    Transport(String),
}

/// Failure of a worker call whose fallback decision depends on the error kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerError {
    /// No usable worker (missing binary, spawn failure, capability absent):
    /// callers may fall back to the legacy in-process reader.
    Unavailable,
    /// A newer preview request superseded this one before it started.
    Stale,
    /// Worker crash, transport failure, or a poisoned path.
    Crash,
    /// Worker reported damaged/unsupported data (message from worker).
    Corrupt(String),
    /// Worker reported a size/pixel/frame limit (message from worker).
    LimitExceeded(String),
    /// The worker did not answer in time and was killed.
    Timeout,
    /// Other worker domain error.
    Other(String),
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable | Self::Crash | Self::Timeout => {
                f.write_str(crate::i18n::tr("Предпросмотр недоступен для этого файла"))
            }
            Self::Stale => f.write_str(STALE_PREVIEW_MESSAGE),
            Self::Corrupt(m) => {
                if m.is_empty() {
                    f.write_str(&crate::i18n::tr("файл повреждён или не поддерживается"))
                } else {
                    f.write_str(&crate::i18n::say(m))
                }
            }
            Self::LimitExceeded(m) => {
                if m.is_empty() {
                    f.write_str(&crate::i18n::tr("Файл слишком большой для предпросмотра"))
                } else {
                    f.write_str(&crate::i18n::say(m))
                }
            }
            Self::Other(m) => f.write_str(&crate::i18n::say(m)),
        }
    }
}

impl From<WorkerError> for String {
    fn from(error: WorkerError) -> Self {
        error.to_string()
    }
}

/// The worker knows no languages: its rows come with Russian labels. Values
/// are translated only where the worker words them, not where the document does.
fn local_rows(rows: Vec<(String, String)>) -> Vec<(String, String)> {
    const WORDED: [&str; 3] = ["Формат страницы", "Цветовой режим", "Превью"];
    rows.into_iter()
        .map(|(name, value)| {
            let value = if WORDED.contains(&name.as_str()) { crate::i18n::say(&value) } else { value };
            (crate::i18n::label(&name).to_string(), value)
        })
        .collect()
}

/// Why a preview call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum PreviewError {
    /// The worker did not answer in time and was killed.
    Timeout,
    /// A newer request superseded this one before it started.
    Stale,
    /// This file crashed or hung the worker earlier in the session.
    Poisoned,
    /// The worker restarted too recently; retry after the given delay.
    Backoff(Duration),
    /// The worker answered with an error or died during the call.
    Worker(String),
}

/// Decoded PDF text payload from the preview worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfTextExtract {
    pub text: String,
    pub truncated: bool,
}

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout | Self::Poisoned | Self::Backoff(_) => {
                f.write_str(crate::i18n::tr("Предпросмотр недоступен для этого файла"))
            }
            Self::Stale => f.write_str(STALE_PREVIEW_MESSAGE),
            Self::Worker(m) => f.write_str(&crate::i18n::say(m)),
        }
    }
}

impl From<PreviewError> for String {
    fn from(e: PreviewError) -> Self {
        e.to_string()
    }
}

/// Message produced for [`PreviewError::Stale`].
pub const STALE_PREVIEW_MESSAGE: &str = "stale preview request";

/// True when `message` is a stale-preview error, including when it is the
/// suffix of a wrapped error (`"…: stale preview request"`).
pub fn is_stale_error(message: &str) -> bool {
    message == STALE_PREVIEW_MESSAGE
        || message
            .strip_suffix(STALE_PREVIEW_MESSAGE)
            .is_some_and(|prefix| prefix.ends_with(": "))
}

/// Resolves the trusted sibling `folderfox-preview-worker` binary next to `folderfox`.
pub fn trusted_worker_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bin_name = if cfg!(windows) {
        "folderfox-preview-worker.exe"
    } else {
        "folderfox-preview-worker"
    };
    let sibling = exe.with_file_name(bin_name);
    if sibling.is_file() {
        return Some(sibling);
    }
    #[cfg(test)]
    for anc in exe.ancestors().skip(1).take(6) {
        let target_bin = anc.join(bin_name);
        if target_bin.is_file() {
            return Some(target_bin);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Watchdog
// ---------------------------------------------------------------------------

/// Kills the child process when not disarmed before the deadline.
struct Watchdog {
    done: Arc<(Mutex<bool>, Condvar)>,
    fired: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Watchdog {
    fn arm(child: Arc<Mutex<Child>>, timeout: Duration) -> Result<Self, String> {
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let fired = Arc::new(AtomicBool::new(false));
        let (d, f) = (done.clone(), fired.clone());
        let handle = thread::Builder::new()
            .name("preview-watchdog".into())
            .spawn(move || {
                let (lock, cv) = &*d;
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let (guard, _) = cv
                    .wait_timeout_while(guard, timeout, |done| !*done)
                    .unwrap_or_else(|e| e.into_inner());
                if !*guard {
                    f.store(true, Ordering::SeqCst);
                    if let Ok(mut c) = child.lock() {
                        let _ = c.kill();
                    }
                }
            })
            .map_err(|e| format!("preview watchdog spawn failed: {e}"))?;
        Ok(Self { done, fired, handle: Some(handle) })
    }

    /// Stops the watchdog; returns `true` when it already killed the child.
    fn disarm(mut self) -> bool {
        {
            let (lock, cv) = &*self.done;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.fired.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------------------
// Backoff
// ---------------------------------------------------------------------------

/// Restart backoff: 1 s, 2 s, 4 s ... capped at 30 s while failures continue.
#[derive(Debug, Default)]
struct Backoff {
    failures: u32,
    retry_at: Option<Instant>,
}

impl Backoff {
    /// `Err(remaining)` while a respawn is still forbidden.
    fn check(&self, now: Instant) -> Result<(), Duration> {
        match self.retry_at {
            Some(at) if at > now => Err(at - now),
            _ => Ok(()),
        }
    }

    fn fail(&mut self, now: Instant) {
        let delay = BACKOFF_BASE
            .saturating_mul(1u32 << self.failures.min(10))
            .min(BACKOFF_MAX);
        self.failures = self.failures.saturating_add(1);
        self.retry_at = Some(now + delay);
    }

    fn success(&mut self) {
        self.failures = 0;
        self.retry_at = None;
    }
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

#[allow(dead_code)]
pub struct PreviewWorkerClient {
    child: Arc<Mutex<Child>>,
    #[cfg(windows)]
    _job: Option<WinJob>,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: AtomicU64,
    capabilities: Vec<String>,
}

/// Windows Job Object with `KILL_ON_JOB_CLOSE` so the worker process is
/// automatically terminated by the kernel if FolderFox exits or crashes (`FEN-011.6`).
#[cfg(windows)]
struct WinJob(windows::Win32::Foundation::HANDLE);

// SAFETY: A Windows Job Object kernel HANDLE can be safely closed from any thread.
#[cfg(windows)]
unsafe impl Send for WinJob {}

#[cfg(windows)]
impl WinJob {
    fn attach(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle as _;
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        unsafe {
            let job = CreateJobObjectW(None, None).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            info.ProcessMemoryLimit = 3usize * 1024 * 1024 * 1024;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .is_ok();
            let proc_handle = HANDLE(child.as_raw_handle());
            if ok && AssignProcessToJobObject(job, proc_handle).is_ok() {
                Some(Self(job))
            } else {
                let _ = CloseHandle(job);
                None
            }
        }
    }
}

#[cfg(windows)]
impl Drop for WinJob {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// Unpacks `tri_count` packed triangles (9 little-endian `f32` each) from a
/// worker frame payload. Shared by STEP tessellation and 3D model loading.
fn unpack_triangles(tri_count: usize, payload: &[u8]) -> Result<Vec<[[f32; 3]; 3]>, CallError> {
    let expected = tri_count
        .checked_mul(36)
        .ok_or_else(|| CallError::Transport("triangle byte size overflow".into()))?;
    if payload.len() != expected {
        return Err(CallError::Transport(format!(
            "mesh payload length {} != expected {expected}",
            payload.len()
        )));
    }
    let mut tris = Vec::with_capacity(tri_count.min(payload.len() / 36));
    for chunk in payload.as_chunks::<36>().0 {
        let f = |i: usize| f32::from_le_bytes([chunk[i], chunk[i + 1], chunk[i + 2], chunk[i + 3]]);
        tris.push([[f(0), f(4), f(8)], [f(12), f(16), f(20)], [f(24), f(28), f(32)]]);
    }
    Ok(tris)
}

/// Client-side hard caps for spreadsheet payloads so a compromised worker
/// cannot make the UI allocate unbounded row/cell structures.
fn validate_sheets(sheets: &[SheetData]) -> Result<(), CallError> {
    const MAX_SHEETS: usize = 64;
    const MAX_ROWS: usize = 2000;
    const MAX_COLS: usize = 100;
    const MAX_TOTAL_CELLS: usize = 100_000;
    const MAX_CELL_TEXT_BYTES: usize = 4096;
    if sheets.len() > MAX_SHEETS {
        return Err(CallError::Transport(format!("sheet payload has {} sheets (cap {MAX_SHEETS})", sheets.len())));
    }
    let mut total_cells = 0usize;
    for sheet in sheets {
        if sheet.rows.len() > MAX_ROWS {
            return Err(CallError::Transport(format!(
                "sheet payload has {} rows (cap {MAX_ROWS})",
                sheet.rows.len()
            )));
        }
        for row in &sheet.rows {
            if row.len() > MAX_COLS {
                return Err(CallError::Transport(format!(
                    "sheet payload has {} columns (cap {MAX_COLS})",
                    row.len()
                )));
            }
            total_cells = total_cells
                .checked_add(row.len())
                .ok_or_else(|| CallError::Transport("sheet cell count overflow".into()))?;
            if total_cells > MAX_TOTAL_CELLS {
                return Err(CallError::Transport(format!(
                    "sheet payload has more than {MAX_TOTAL_CELLS} cells"
                )));
            }
            for cell in row {
                if cell.text.len() > MAX_CELL_TEXT_BYTES {
                    return Err(CallError::Transport(format!(
                        "sheet cell text has {} bytes (cap {MAX_CELL_TEXT_BYTES})",
                        cell.text.len()
                    )));
                }
            }
        }
    }
    Ok(())
}

#[allow(dead_code)]
impl PreviewWorkerClient {
    pub fn spawn_trusted() -> Result<Self, SpawnError> {
        let path = trusted_worker_path().ok_or_else(|| {
            SpawnError::Unavailable("folderfox-preview-worker binary not found alongside folderfox".to_string())
        })?;
        Self::spawn_at(&path)
    }

    pub fn spawn_at(worker_exe: &Path) -> Result<Self, SpawnError> {
        Self::spawn_with_env(worker_exe, &[])
    }

    /// Spawns the worker with extra environment variables (tests use this to
    /// switch the worker into its hidden hang/crash modes).
    pub fn spawn_with_env(worker_exe: &Path, envs: &[(&str, &str)]) -> Result<Self, SpawnError> {
        let mut cmd = Command::new(worker_exe);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(SpawnError::Unavailable(format!("failed to spawn preview worker: {e}")));
            }
            Err(e) => return Err(SpawnError::Failed(format!("failed to spawn preview worker: {e}"))),
        };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(SpawnError::Failed("preview worker stdio unavailable".to_string()));
        };
        #[cfg(windows)]
        let job = WinJob::attach(&child);
        let mut client = Self {
            child: Arc::new(Mutex::new(child)),
            #[cfg(windows)]
            _job: job,
            stdin: BufWriter::new(stdin),
            stdout: BufReader::new(stdout),
            next_id: AtomicU64::new(1),
            capabilities: Vec::new(),
        };
        // From here on `Drop` kills the child on any early return.
        let dog = Watchdog::arm(client.child.clone(), HANDSHAKE_TIMEOUT).map_err(SpawnError::Failed)?;
        let hello = client.handshake().map_err(SpawnError::Failed);
        if dog.disarm() {
            return Err(SpawnError::Failed("preview worker handshake timed out".to_string()));
        }
        client.capabilities = hello?;
        Ok(client)
    }

    fn handshake(&mut self) -> Result<Vec<String>, String> {
        write_frame(
            &mut self.stdin,
            &Request::Hello {
                major: PROTOCOL_MAJOR,
                minor: PROTOCOL_MINOR,
                build_id: env!("CARGO_PKG_VERSION").to_string(),
            },
            &[],
        )
        .map_err(|e| format!("handshake write failed: {e}"))?;
        let (resp, _): (Response, Vec<u8>) = read_frame(&mut self.stdout)
            .map_err(|e| format!("handshake read failed: {e}"))?
            .ok_or_else(|| "preview worker closed before HelloAck".to_string())?;
        match resp {
            Response::HelloAck { major, build_id, capabilities, .. } if major == PROTOCOL_MAJOR => {
                if build_id != env!("CARGO_PKG_VERSION") {
                    return Err(format!(
                        "preview worker version mismatch: worker={build_id}, host={}",
                        env!("CARGO_PKG_VERSION")
                    ));
                }
                Ok(capabilities)
            }
            Response::HelloAck { major, .. } => Err(format!("incompatible worker protocol major {major}")),
            Response::Error { message, .. } => Err(message),
            other => Err(format!("unexpected handshake response: {other:?}")),
        }
    }

    pub fn capabilities(&self) -> &[String] {
        &self.capabilities
    }

    fn has_capability(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }

    fn next_request_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn exchange(&mut self, req: &Request) -> Result<(Response, Vec<u8>), CallError> {
        write_frame(&mut self.stdin, req, &[])
            .map_err(|e| CallError::Transport(format!("worker write failed: {e}")))?;
        read_frame(&mut self.stdout)
            .map_err(|e| CallError::Transport(format!("worker read failed: {e}")))?
            .ok_or_else(|| CallError::Transport("preview worker exited unexpectedly".into()))
    }

    fn render_pdf_page_inner(
        &mut self,
        generation: u64,
        path: &Path,
        page_index: u32,
        max_side: u32,
    ) -> Result<(u32, u32, Vec<u8>), CallError> {
        let request_id = self.next_request_id();
        let (resp, payload) = self.exchange(&Request::RenderPdfPage {
            request_id,
            generation,
            path: NativePath::from_path(path),
            page_index,
            max_side,
        })?;
        match resp {
            Response::PdfPageReady { request_id: rid, generation: rgen, width, height, .. } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                let expected = checked_rgba_len(width, height).map_err(CallError::Transport)?;
                if payload.len() != expected {
                    return Err(CallError::Transport(format!(
                        "worker payload length {} != expected {expected}",
                        payload.len()
                    )));
                }
                Ok((width, height, payload))
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn doc_opened_call(
        &mut self,
        request_id: u64,
        generation: u64,
        req: Request,
    ) -> Result<(usize, Vec<(String, String)>), CallError> {
        let (resp, _) = self.exchange(&req)?;
        match resp {
            Response::DocOpened { request_id: rid, generation: rgen, page_count, info } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                Ok((page_count, local_rows(info)))
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn pdf_text_inner(&mut self, path: &Path, max_bytes: usize) -> Result<PdfTextExtract, CallError> {
        if self.has_capability("pdf-text:v2") {
            let max_bytes = max_bytes.min(MAX_PDF_TEXT_V2_BYTES);
            let max_u32 = u32::try_from(max_bytes)
                .map_err(|_| CallError::Transport("PDF text byte cap overflows u32".into()))?;
            let (resp, payload) = self.exchange(&Request::ExtractPdfTextV2 {
                path: NativePath::from_path(path),
                max_bytes: max_u32,
            })?;
            match resp {
                Response::PdfTextV2 { byte_len, truncated } => {
                    let text = validate_pdf_text_v2(byte_len, &payload).map_err(CallError::Transport)?;
                    if text.len() > max_bytes {
                        return Err(CallError::Transport(format!(
                            "worker PDF text {} bytes exceeds requested cap {max_bytes}",
                            text.len()
                        )));
                    }
                    Ok(PdfTextExtract { text: text.to_string(), truncated })
                }
                Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
                other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
            }
        } else {
            let max_bytes = max_bytes.min(MAX_PDF_TEXT_BYTES);
            let (resp, payload) = self.exchange(&Request::PdfText {
                path: NativePath::from_path(path),
                max_bytes,
            })?;
            if !payload.is_empty() {
                return Err(CallError::Transport("unexpected legacy PDF text payload".into()));
            }
            match resp {
                Response::PdfText { text } => {
                    if text.len() > max_bytes {
                        return Err(CallError::Transport(format!(
                            "worker PDF text {} bytes exceeds v1 cap {max_bytes}",
                            text.len()
                        )));
                    }
                    let truncated = max_bytes > 0 && text.len() >= max_bytes;
                    Ok(PdfTextExtract { text, truncated })
                }
                Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
                other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
            }
        }
    }

    fn pdf_info_inner(&mut self, path: &Path) -> Result<(usize, Vec<(String, String)>), CallError> {
        let rid = self.next_request_id();
        self.doc_opened_call(
            rid,
            1,
            Request::PdfInfo { request_id: rid, generation: 1, path: NativePath::from_path(path) },
        )
    }

    fn doc_open_inner(&mut self, path: &Path) -> Result<(usize, Vec<(String, String)>), CallError> {
        let rid = self.next_request_id();
        self.doc_opened_call(
            rid,
            1,
            Request::DocOpen { request_id: rid, generation: 1, path: NativePath::from_path(path) },
        )
    }

    fn bgra_call(
        &mut self,
        request_id: u64,
        generation: u64,
        req: Request,
    ) -> Result<BgraWithInfo, CallError> {
        let (resp, payload) = self.exchange(&req)?;
        match resp {
            Response::BgraReady { request_id: rid, generation: rgen, width, height, info } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                let expected = checked_rgba_len(width, height).map_err(CallError::Transport)?;
                if payload.len() != expected {
                    return Err(CallError::Transport(format!(
                        "worker payload length {} != expected {expected}",
                        payload.len()
                    )));
                }
                Ok(((width, height, payload), local_rows(info)))
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn step_tessellate_inner(&mut self, generation: u64, path: &Path) -> Result<Vec<[[f32; 3]; 3]>, CallError> {
        let request_id = self.next_request_id();
        let (resp, payload) = self.exchange(&Request::StepTessellate {
            request_id,
            generation,
            path: NativePath::from_path(path),
        })?;
        match resp {
            Response::StepMeshReady { request_id: rid, generation: rgen, tri_count } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                unpack_triangles(tri_count, &payload)
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn model3d_load_inner(
        &mut self,
        generation: u64,
        path: &Path,
        ext: &str,
    ) -> Result<Vec<[[f32; 3]; 3]>, CallError> {
        if !self.has_capability("model3d") {
            return Err(CallError::Unavailable("worker lacks model3d capability".into()));
        }
        let request_id = self.next_request_id();
        let (resp, payload) = self.exchange(&Request::Model3dLoad {
            request_id,
            generation,
            path: NativePath::from_path(path),
            ext: ext.to_string(),
        })?;
        match resp {
            Response::StepMeshReady { request_id: rid, generation: rgen, tri_count } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                unpack_triangles(tri_count, &payload)
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn decode_photo_inner(
        &mut self,
        generation: u64,
        path: &Path,
        max_side: u32,
    ) -> Result<WorkerBgra, CallError> {
        if !self.has_capability("photo") {
            return Err(CallError::Unavailable("worker lacks photo capability".into()));
        }
        let request_id = self.next_request_id();
        let ((width, height, payload), info) = self.bgra_call(
            request_id,
            generation,
            Request::PhotoDecode {
                request_id,
                generation,
                path: NativePath::from_path(path),
                max_side,
            },
        )?;
        Ok((width, height, payload, info))
    }

    fn inspect_audio_inner(
        &mut self,
        path: &Path,
        cover_max_side: u32,
    ) -> Result<(AudioMeta, Option<(u32, u32, Vec<u8>)>), CallError> {
        if !self.has_capability("audio") {
            return Err(CallError::Unavailable("worker lacks audio capability".into()));
        }
        let generation = 1;
        let request_id = self.next_request_id();
        let (resp, payload) = self.exchange(&Request::AudioInspect {
            request_id,
            generation,
            path: NativePath::from_path(path),
            cover_max_side,
        })?;
        match resp {
            Response::AudioReady { request_id: rid, generation: rgen, meta, cover_w, cover_h } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                let cover = if cover_w > 0 && cover_h > 0 {
                    let expected = checked_rgba_len(cover_w, cover_h).map_err(CallError::Transport)?;
                    if payload.len() != expected {
                        return Err(CallError::Transport(format!(
                            "worker payload length {} != expected {expected}",
                            payload.len()
                        )));
                    }
                    Some((cover_w, cover_h, payload))
                } else {
                    if cover_w != 0 || cover_h != 0 || !payload.is_empty() {
                        return Err(CallError::Transport("unexpected audio cover payload".into()));
                    }
                    None
                };
                Ok((meta, cover))
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn inspect_pe_inner(&mut self, path: &Path) -> Result<PeMeta, CallError> {
        if !self.has_capability("pe") {
            return Err(CallError::Unavailable("worker lacks pe capability".into()));
        }
        let generation = 1;
        let request_id = self.next_request_id();
        let (resp, payload) = self.exchange(&Request::PeInspect {
            request_id,
            generation,
            path: NativePath::from_path(path),
        })?;
        if !payload.is_empty() {
            return Err(CallError::Transport("unexpected PE payload".into()));
        }
        match resp {
            Response::PeReady { request_id: rid, generation: rgen, meta } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                Ok(meta)
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn read_sheet_inner(
        &mut self,
        generation: u64,
        path: &Path,
        ext: &str,
        decimal_comma: bool,
    ) -> Result<SheetResult, CallError> {
        if !self.has_capability("sheet") {
            return Err(CallError::Unavailable("worker lacks sheet capability".into()));
        }
        let request_id = self.next_request_id();
        let (resp, payload) = self.exchange(&Request::SheetRead {
            request_id,
            generation,
            path: NativePath::from_path(path),
            ext: ext.to_string(),
            decimal_comma,
        })?;
        match resp {
            Response::SheetReady {
                request_id: rid,
                generation: rgen,
                sheet_count,
                total_sheets,
                meta,
            } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                let sheets: Vec<SheetData> = serde_json::from_slice(&payload)
                    .map_err(|e| CallError::Transport(format!("invalid sheet payload: {e}")))?;
                if sheets.len() != sheet_count {
                    return Err(CallError::Transport(format!(
                        "sheet payload count {} != expected {sheet_count}",
                        sheets.len()
                    )));
                }
                validate_sheets(&sheets)?;
                Ok(SheetResult { sheets, total_sheets, meta })
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn code_highlight_inner(
        &mut self,
        generation: u64,
        text: &str,
        name: &str,
        ext: &str,
        dark: bool,
    ) -> Result<Option<Vec<CodeSpan>>, CallError> {
        let request_id = self.next_request_id();
        let (resp, _) = self.exchange(&Request::CodeHighlight {
            request_id,
            generation,
            text: text.to_string(),
            name: name.to_string(),
            ext: ext.to_string(),
            dark,
        })?;
        match resp {
            Response::CodeSpansReady { request_id: rid, generation: rgen, spans } => {
                if rid != request_id || rgen != generation {
                    return Err(CallError::Transport("stale or mismatched worker response".into()));
                }
                Ok(spans)
            }
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }

    fn ok_call(&mut self, req: Request) -> Result<(), CallError> {
        let (resp, _) = self.exchange(&req)?;
        match resp {
            Response::OkAck => Ok(()),
            Response::Error { code, message, .. } => Err(CallError::Domain(code, message)),
            other => Err(CallError::Transport(format!("unexpected worker response: {other:?}"))),
        }
    }
}

impl Drop for PreviewWorkerClient {
    fn drop(&mut self) {
        // Kill first: a hung worker never reads a `Shutdown` frame and a full
        // pipe could block the write. The worker is stateless, so this is safe.
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// ---------------------------------------------------------------------------
// Slots
// ---------------------------------------------------------------------------

/// Identity of a file when it poisoned the worker: (mtime, size). A rewritten
/// file gets a fresh try instead of staying refused for the whole session.
type PoisonStamp = (Option<SystemTime>, Option<u64>);

fn poison_stamp(path: &Path) -> PoisonStamp {
    match std::fs::metadata(path) {
        Ok(m) => (m.modified().ok(), Some(m.len())),
        Err(_) => (None, None),
    }
}

#[derive(Default)]
struct Health {
    backoff: Backoff,
    /// Paths that crashed or hung the worker, with the stamp they had then.
    poisoned: HashMap<PathBuf, PoisonStamp>,
}

impl Health {
    fn is_poisoned(&mut self, path: &Path) -> bool {
        let Some(stamp) = self.poisoned.get(path).copied() else {
            return false;
        };
        if stamp == poison_stamp(path) {
            true
        } else {
            self.poisoned.remove(path);
            false
        }
    }
}

type Spawner = Box<dyn Fn() -> Result<PreviewWorkerClient, SpawnError> + Send + Sync>;

/// One lazily spawned worker with its own lock, deadline handling and backoff.
struct Slot {
    client: Mutex<Option<PreviewWorkerClient>>,
    health: Mutex<Health>,
    /// Latest interactive render generation per preview scope (`scope_id -> gen`).
    /// Keeping generations per-preview ensures one window or Quick Look never
    /// invalidates an active preview in another window.
    latest_by_scope: Mutex<HashMap<u64, u64>>,
    spawner: Spawner,
}

impl Slot {
    fn new(spawner: Spawner) -> Self {
        Self {
            client: Mutex::new(None),
            health: Mutex::new(Health::default()),
            latest_by_scope: Mutex::new(HashMap::new()),
            spawner,
        }
    }

    fn health(&self) -> std::sync::MutexGuard<'_, Health> {
        self.health.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn register_scope(&self, scope: u64) {
        if scope == 0 {
            return;
        }
        self.latest_by_scope.lock().unwrap_or_else(|e| e.into_inner()).insert(scope, 0);
    }

    fn set_scope_generation(&self, scope: u64, generation: u64) {
        if scope == 0 || generation == 0 {
            return;
        }
        let mut map = self.latest_by_scope.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get_mut(&scope)
            && generation > *entry
        {
            *entry = generation;
        }
    }

    fn drop_scope(&self, scope: u64) {
        if scope == 0 {
            return;
        }
        self.latest_by_scope.lock().unwrap_or_else(|e| e.into_inner()).remove(&scope);
    }

    fn check_and_advance(&self, scope: u64, generation: u64) -> bool {
        if scope == 0 || generation == 0 {
            return true;
        }
        let mut map = self.latest_by_scope.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get_mut(&scope) else {
            return false;
        };
        if generation < *entry {
            return false;
        }
        if generation > *entry {
            *entry = generation;
        }
        true
    }

    fn is_stale(&self, scope: u64, generation: u64) -> bool {
        if scope == 0 || generation == 0 {
            return false;
        }
        let map = self.latest_by_scope.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&scope).is_none_or(|&latest| generation < latest)
    }

    /// Runs `f` against the slot's worker under `timeout`.
    ///
    /// `scope == 0 || generation == 0` means "never stale". Otherwise the call
    /// fails with `Stale` if a newer generation was requested for the same
    /// `scope` (or `scope` was dropped) before this call got the worker. Calls
    /// on one slot are serialized; a waiting call is bounded by the deadline of
    /// the one in flight.
    fn call_core<T>(
        &self,
        scope: u64,
        generation: u64,
        path: Option<&Path>,
        timeout: Duration,
        f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
    ) -> Result<T, CallFailure> {
        self.call_core_with_cancel(scope, generation, path, timeout, None, f)
    }

    /// Like [`Self::call_core`], but fails with `Stale` when `cancel` is
    /// already set both at entry and right after acquiring the slot lock, so a
    /// cancelled search worker never queues an extraction behind interactive
    /// preview traffic.
    fn call_core_with_cancel<T>(
        &self,
        scope: u64,
        generation: u64,
        path: Option<&Path>,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
        f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
    ) -> Result<T, CallFailure> {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(CallFailure::Stale);
        }
        if !self.check_and_advance(scope, generation) {
            return Err(CallFailure::Stale);
        }
        if let Some(p) = path {
            let mut health = self.health();
            if health.is_poisoned(p) {
                return Err(CallFailure::Poisoned);
            }
        }
        if thumb_aborted() {
            return Err(CallFailure::Stale);
        }
        let mut guard = self.client.lock().unwrap_or_else(|e| e.into_inner());
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed))
            || self.is_stale(scope, generation)
            || thumb_aborted()
        {
            return Err(CallFailure::Stale);
        }
        if guard.is_none() {
            if let Err(wait) = self.health().backoff.check(Instant::now()) {
                return Err(CallFailure::Backoff(wait));
            }
            match (self.spawner)() {
                Ok(c) => *guard = Some(c),
                Err(SpawnError::Unavailable(e)) => {
                    // Missing worker binary: no backoff, so every call keeps
                    // reporting `Unavailable` (never `Backoff`/`Crash`).
                    return Err(CallFailure::Unavailable(e));
                }
                Err(SpawnError::Failed(e)) => {
                    self.health().backoff.fail(Instant::now());
                    return Err(CallFailure::SpawnFailed(e));
                }
            }
        }
        let Some(client) = guard.as_mut() else {
            return Err(CallFailure::SpawnFailed("preview worker unavailable".into()));
        };
        let dog = match Watchdog::arm(client.child.clone(), timeout) {
            Ok(d) => d,
            Err(e) => return Err(CallFailure::SpawnFailed(e)),
        };
        let result = f(client);
        let fired = dog.disarm();
        if fired {
            *guard = None;
            self.record_failure(path);
            return Err(CallFailure::Timeout);
        }
        match result {
            Ok(v) => {
                self.health().backoff.success();
                Ok(v)
            }
            Err(CallError::Domain(code, m)) => {
                self.health().backoff.success();
                Err(CallFailure::Domain(code, m))
            }
            Err(CallError::Unavailable(m)) => {
                self.health().backoff.success();
                Err(CallFailure::Unavailable(m))
            }
            Err(CallError::Transport(m)) => {
                *guard = None;
                self.record_failure(path);
                Err(CallFailure::Transport(m))
            }
        }
    }

    /// Runs `f` against the slot's worker under `timeout`.
    ///
    /// `scope == 0 || generation == 0` means "never stale". Otherwise the call
    /// fails with `Stale` if a newer generation was requested for the same
    /// `scope` (or `scope` was dropped) before this call got the worker. Calls
    /// on one slot are serialized; a waiting call is bounded by the deadline of
    /// the one in flight.
    fn call<T>(
        &self,
        scope: u64,
        generation: u64,
        path: Option<&Path>,
        timeout: Duration,
        f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
    ) -> Result<T, PreviewError> {
        self.call_with_cancel(scope, generation, path, timeout, None, f)
    }

    /// Like [`Self::call`], with an optional cancellation flag checked before
    /// and after waiting for the slot lock.
    fn call_with_cancel<T>(
        &self,
        scope: u64,
        generation: u64,
        path: Option<&Path>,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
        f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
    ) -> Result<T, PreviewError> {
        self.call_core_with_cancel(scope, generation, path, timeout, cancel, f)
            .map_err(|e| match e {
                CallFailure::Timeout => PreviewError::Timeout,
                CallFailure::Stale => PreviewError::Stale,
                CallFailure::Poisoned => PreviewError::Poisoned,
                CallFailure::Backoff(d) => PreviewError::Backoff(d),
                CallFailure::SpawnFailed(m)
                | CallFailure::Unavailable(m)
                | CallFailure::Domain(_, m)
                | CallFailure::Transport(m) => PreviewError::Worker(m),
            })
    }

    /// Like [`Self::call`], but preserving the error kind so callers can
    /// fall back to the in-process reader only when the worker is unavailable.
    fn call_worker<T>(
        &self,
        scope: u64,
        generation: u64,
        path: Option<&Path>,
        timeout: Duration,
        f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
    ) -> Result<T, WorkerError> {
        self.call_core(scope, generation, path, timeout, f).map_err(|e| match e {
            CallFailure::Timeout => WorkerError::Timeout,
            CallFailure::Stale => WorkerError::Stale,
            CallFailure::Poisoned | CallFailure::Backoff(_) => WorkerError::Crash,
            CallFailure::Unavailable(_) => WorkerError::Unavailable,
            CallFailure::SpawnFailed(_) => WorkerError::Crash,
            CallFailure::Domain(ErrorCode::LimitExceeded, m) => WorkerError::LimitExceeded(m),
            CallFailure::Domain(ErrorCode::Corrupt | ErrorCode::NotFound, m) => WorkerError::Corrupt(m),
            CallFailure::Domain(ErrorCode::Cancelled, _) => WorkerError::Stale,
            CallFailure::Domain(ErrorCode::Unsupported, m) => WorkerError::Other(m),
            CallFailure::Domain(
                ErrorCode::InvalidRequest | ErrorCode::Internal | ErrorCode::IncompatibleProtocol,
                m,
            ) => WorkerError::Other(m),
            CallFailure::Transport(_) => WorkerError::Crash,
        })
    }

    fn record_failure(&self, path: Option<&Path>) {
        let mut h = self.health();
        h.backoff.fail(Instant::now());
        if let Some(p) = path {
            h.poisoned.insert(p.to_path_buf(), poison_stamp(p));
        }
    }

    /// Takes the idle worker out of the slot and asks it to exit cleanly.
    /// Safe to call from any thread: a waiting call is allowed to finish first
    /// and the next preview request spawns a fresh worker on demand.
    fn shutdown(&self) {
        let client = {
            let mut guard = self.client.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        if let Some(mut client) = client {
            if let Ok(dog) = Watchdog::arm(client.child.clone(), LIGHT_TIMEOUT) {
                let _ = client.exchange(&Request::Shutdown);
                let _ = dog.disarm();
            }
            // Dropping `client` reaps (or kills) the worker if it is still alive.
        }
    }

    /// Best-effort cache clear that never waits for a busy slot.
    fn try_clear(&self, req: Request) {
        let Ok(mut guard) = self.client.try_lock() else {
            return;
        };
        let Some(client) = guard.as_mut() else {
            return;
        };
        let Ok(dog) = Watchdog::arm(client.child.clone(), LIGHT_TIMEOUT) else {
            return;
        };
        let res = client.ok_call(req);
        let fired = dog.disarm();
        if fired || matches!(res, Err(CallError::Transport(_))) {
            *guard = None;
            self.health().backoff.fail(Instant::now());
        }
    }
}

/// Spawns preview workers from a single persistent thread so Linux
/// `PR_SET_PDEATHSIG` only fires when the FolderFox process itself exits,
/// never when a short-lived content-search or pool thread terminates.
fn spawn_from_persistent_thread() -> Result<PreviewWorkerClient, SpawnError> {
    use std::sync::mpsc;
    static SPAWNER_TX: std::sync::OnceLock<mpsc::Sender<mpsc::SyncSender<Result<PreviewWorkerClient, SpawnError>>>> =
        std::sync::OnceLock::new();
    let tx = SPAWNER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<mpsc::SyncSender<Result<PreviewWorkerClient, SpawnError>>>();
        let _ = std::thread::Builder::new()
            .name("folderfox-worker-spawner".into())
            .spawn(move || {
                while let Ok(reply) = rx.recv() {
                    let _ = reply.send(PreviewWorkerClient::spawn_trusted());
                }
            });
        tx
    });
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    tx.send(reply_tx)
        .map_err(|_| SpawnError::Failed("preview worker spawner thread unavailable".to_string()))?;
    reply_rx
        .recv()
        .map_err(|_| SpawnError::Failed("preview worker spawner thread exited".to_string()))?
}

fn trusted_spawner() -> Spawner {
    Box::new(spawn_from_persistent_thread)
}

/// Interactive renders (preview pane and Quick Look).
static RENDER: LazyLock<Slot> = LazyLock::new(|| Slot::new(trusted_spawner()));
/// Dedicated thumbnail renders so grid folders never starve interactive previews.
static THUMB: LazyLock<Slot> = LazyLock::new(|| Slot::new(trusted_spawner()));
/// Lightweight metadata (details columns, properties).
static META: LazyLock<Slot> = LazyLock::new(|| Slot::new(trusted_spawner()));

static NEXT_RENDER_SCOPE: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static ACTIVE_RENDER_SCOPE: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
    static IN_THUMB_SLOT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static THUMB_ABORT: std::cell::RefCell<Option<(Arc<AtomicU64>, u64)>> = const { std::cell::RefCell::new(None) };
}

/// Runs a background thumbnail step with a generation guard checked before the
/// `THUMB` worker slot may spawn a process, closing the race with tray shutdown.
pub fn with_thumb_abort<R>(generation: Arc<AtomicU64>, expected: u64, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<(Arc<AtomicU64>, u64)>);
    impl Drop for Reset {
        fn drop(&mut self) {
            let prev = self.0.take();
            THUMB_ABORT.with(|c| *c.borrow_mut() = prev);
        }
    }
    let prev = THUMB_ABORT.with(|c| c.borrow_mut().replace((generation, expected)));
    let _reset = Reset(prev);
    f()
}

fn thumb_aborted() -> bool {
    THUMB_ABORT.with(|c| {
        c.borrow()
            .as_ref()
            .is_some_and(|(generation, expected)| generation.load(Ordering::Acquire) != *expected)
    })
}

/// Runs `f` routed to the dedicated [`THUMB`] worker process instead of [`RENDER`],
/// preventing background thumbnail decoding from blocking interactive previews.
pub fn with_thumb_slot<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            IN_THUMB_SLOT.with(|c| c.set(self.0));
        }
    }
    let prev = IN_THUMB_SLOT.with(|c| c.replace(true));
    let _reset = Reset(prev);
    f()
}

/// Allocates and registers a unique render scope ID for one `Preview` instance.
pub fn next_render_scope() -> u64 {
    let scope = NEXT_RENDER_SCOPE.fetch_add(1, Ordering::Relaxed);
    RENDER.register_scope(scope);
    scope
}

/// Advances the interactive render generation for `scope` so queued renders
/// waiting on `RENDER` for an earlier file in the same preview are discarded
/// as `Stale` before IPC, without affecting other windows or Quick Look.
pub fn set_render_generation(scope: u64, generation: u64) {
    RENDER.set_scope_generation(scope, generation);
}

/// Removes `scope` from the render generation table when a `Preview` drops.
pub fn drop_render_scope(scope: u64) {
    RENDER.drop_scope(scope);
}

/// Shuts down every idle preview worker so hiding to the tray releases their
/// RAM. Callers should run this off the UI thread; the next preview request
/// respawns a worker automatically.
pub fn shutdown_all() {
    RENDER.shutdown();
    THUMB.shutdown();
    META.shutdown();
}

/// Runs `f` with `(scope, generation)` bound to the current worker thread so
/// all `RENDER` calls made inside `f` carry that preview's generation.
pub fn with_render_scope<R>(scope: u64, generation: u64, f: impl FnOnce() -> R) -> R {
    struct Reset((u64, u64));
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE_RENDER_SCOPE.with(|c| c.set(self.0));
        }
    }
    let prev = ACTIVE_RENDER_SCOPE.with(|c| c.replace((scope, generation)));
    let _reset = Reset(prev);
    f()
}

/// Generation of the active preview render scope (`0` outside a preview load).
pub fn active_render_generation() -> u64 {
    ACTIVE_RENDER_SCOPE.with(|c| c.get().1)
}

fn resolve_worker_generation(generation: u64) -> (u64, u64) {
    let (scope, active) = ACTIVE_RENDER_SCOPE.with(|c| c.get());
    if generation != 0 {
        (scope, generation)
    } else if active != 0 {
        (scope, active)
    } else {
        (0, 0)
    }
}

fn effective_slot<'a>(slot: &'a Slot, render: &'a Slot, thumb: &'a Slot) -> (&'a Slot, bool) {
    if std::ptr::eq(slot, render) && IN_THUMB_SLOT.with(std::cell::Cell::get) {
        (thumb, true)
    } else {
        (slot, false)
    }
}

fn run<T>(
    slot: &Slot,
    path: Option<&Path>,
    timeout: Duration,
    f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
) -> Result<T, String> {
    let (target, is_thumb) = effective_slot(slot, &RENDER, &THUMB);
    if is_thumb {
        return run_with_scope(target, 0, 0, path, timeout, f);
    }
    let (scope, generation) = ACTIVE_RENDER_SCOPE.with(std::cell::Cell::get);
    run_with_scope(target, scope, generation, path, timeout, f)
}

/// Like [`run`], with an explicit `(scope, generation)` (`0` = never stale).
fn run_with_scope<T>(
    slot: &Slot,
    scope: u64,
    generation: u64,
    path: Option<&Path>,
    timeout: Duration,
    f: impl FnOnce(&mut PreviewWorkerClient) -> Result<T, CallError>,
) -> Result<T, String> {
    slot.call(scope, generation, path, timeout, f).map_err(|e| e.to_string())
}

pub fn pdf_info(path: &Path) -> Result<(usize, Vec<(String, String)>), String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| c.pdf_info_inner(path))
}

/// Page count only, on the metadata slot (never blocked by a heavy render).
pub fn pdf_page_count_light(path: &Path) -> Result<usize, String> {
    run_with_scope(&META, 0, 0, Some(path), LIGHT_TIMEOUT, |c| c.pdf_info_inner(path)).map(|(pages, _)| pages)
}

/// Extracts bounded text from a PDF for content search. Uses the metadata
/// slot with a short deadline so preview rendering is never blocked, and
/// returns a stale error without spawning or invoking the worker once
/// `cancel` is set (checked before and after waiting for the metadata slot).
pub fn extract_pdf_text_cancellable(
    path: &Path,
    max_bytes: usize,
    cancel: &AtomicBool,
) -> Result<PdfTextExtract, PreviewError> {
    META.call_with_cancel(0, 0, Some(path), LIGHT_TIMEOUT, Some(cancel), |c| {
        c.pdf_text_inner(path, max_bytes)
    })
}

pub fn pdf_render_page_rgba(path: &Path, page_index: usize, side: u32) -> Result<(u32, u32, Vec<u8>), String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| c.render_pdf_page_inner(1, path, page_index as u32, side))
}

pub fn pdf_render_region(
    path: &Path,
    page_index: usize,
    region: [f32; 4],
    out_w: u32,
    out_h: u32,
) -> Result<(u32, u32, Vec<u8>), String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| {
        let rid = c.next_request_id();
        c.bgra_call(
            rid,
            1,
            Request::PdfRenderRegion {
                request_id: rid,
                generation: 1,
                path: NativePath::from_path(path),
                page_index: page_index as u32,
                region,
                out_w,
                out_h,
            },
        )
        .map(|(bgra, _)| bgra)
    })
}

pub fn pdf_clear_cache() {
    RENDER.try_clear(Request::PdfClearCache);
    THUMB.try_clear(Request::PdfClearCache);
}

pub fn doc_open(path: &Path) -> Result<(usize, Vec<(String, String)>), String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| c.doc_open_inner(path))
}

pub fn doc_render_page(path: &Path, page_index: usize, side: u32) -> Result<(u32, u32, Vec<u8>), String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| {
        let rid = c.next_request_id();
        c.bgra_call(
            rid,
            1,
            Request::DocRenderPage {
                request_id: rid,
                generation: 1,
                path: NativePath::from_path(path),
                page_index: page_index as u32,
                side,
            },
        )
        .map(|(bgra, _)| bgra)
    })
}

pub fn doc_clear_cache() {
    RENDER.try_clear(Request::DocClearCache);
    THUMB.try_clear(Request::DocClearCache);
}

pub fn figma_render(path: &Path, side: u32) -> Result<BgraWithInfo, String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| {
        let rid = c.next_request_id();
        c.bgra_call(
            rid,
            1,
            Request::FigmaRender {
                request_id: rid,
                generation: 1,
                path: NativePath::from_path(path),
                side,
            },
        )
    })
}

pub fn psd_load(path: &Path) -> Result<BgraWithInfo, String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| {
        let rid = c.next_request_id();
        c.bgra_call(rid, 1, Request::PsdLoad { request_id: rid, generation: 1, path: NativePath::from_path(path) })
    })
}

pub fn svg_render(path: &Path, side: u32) -> Result<BgraWithInfo, String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| {
        let rid = c.next_request_id();
        c.bgra_call(
            rid,
            1,
            Request::SvgRender { request_id: rid, generation: 1, path: NativePath::from_path(path), side },
        )
    })
}

pub fn svg_render_region(
    path: &Path,
    region: [f32; 4],
    out_w: u32,
    out_h: u32,
) -> Result<(u32, u32, Vec<u8>), String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| {
        let rid = c.next_request_id();
        c.bgra_call(
            rid,
            1,
            Request::SvgRenderRegion {
                request_id: rid,
                generation: 1,
                path: NativePath::from_path(path),
                region,
                out_w,
                out_h,
            },
        )
        .map(|(bgra, _)| bgra)
    })
}

pub fn svg_clear_cache() {
    RENDER.try_clear(Request::SvgClearCache);
    THUMB.try_clear(Request::SvgClearCache);
}

/// The AV1 picture in `obu`, as `av1.rs` of the worker describes it. A
/// process of its own for each: thumbnails do not wait for the preview pane.
pub fn decode_av1(obu: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::{Read as _, Write as _};
    #[cfg(not(test))]
    let exe = trusted_worker_path().ok_or_else(|| "folderfox-preview-worker binary not found alongside folderfox".to_string())?;
    #[cfg(test)]
    let exe = tests::worker_path();
    let mut cmd = Command::new(exe);
    cmd.arg("--av1").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("failed to spawn preview worker: {e}"))?;
    #[cfg(windows)]
    let _job = WinJob::attach(&child);
    let pipes = (child.stdin.take(), child.stdout.take());
    struct Reap(Arc<Mutex<Child>>);
    impl Drop for Reap {
        fn drop(&mut self) {
            if let Ok(mut c) = self.0.lock() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
    let child = Arc::new(Mutex::new(child));
    let _reap = Reap(child.clone());
    let dog = Watchdog::arm(child.clone(), HEAVY_TIMEOUT)?;
    let mut out = Vec::new();
    if let (Some(mut stdin), Some(stdout)) = pipes {
        // It reads everything before it writes; closing the pipe is the end.
        if stdin.write_all(obu).is_ok() {
            drop(stdin);
            let _ = stdout.take(MAX_AV1_BYTES).read_to_end(&mut out);
        }
    }
    dog.disarm();
    Ok(out)
}

pub fn step_tessellate(path: &Path) -> Result<Vec<[[f32; 3]; 3]>, String> {
    run(&RENDER, Some(path), HEAVY_TIMEOUT, |c| c.step_tessellate_inner(1, path))
}

/// Loads an untrusted 3D model in the isolated worker process.
pub fn load_model3d(path: &Path, ext: &str, generation: u64) -> Result<Vec<[[f32; 3]; 3]>, WorkerError> {
    let (scope, generation) = resolve_worker_generation(generation);
    RENDER.call_worker(scope, generation, Some(path), HEAVY_TIMEOUT, |c| {
        c.model3d_load_inner(generation, path, ext)
    })
}

/// Decodes an untrusted modern photo in the isolated worker process.
pub fn decode_photo(path: &Path, max_side: u32, generation: u64) -> Result<WorkerBgra, WorkerError> {
    let (scope, generation) = resolve_worker_generation(generation);
    RENDER.call_worker(scope, generation, Some(path), HEAVY_TIMEOUT, |c| {
        c.decode_photo_inner(generation, path, max_side)
    })
}

/// Decodes a modern photo thumbnail on the dedicated isolated `THUMB` slot.
pub fn decode_photo_thumb(path: &Path, max_side: u32) -> Result<WorkerBgra, WorkerError> {
    THUMB.call_worker(0, 0, Some(path), HEAVY_TIMEOUT, |c| c.decode_photo_inner(1, path, max_side))
}

/// Reads audio tags and optional cover art in the isolated worker on the
/// metadata slot, so a heavy render cannot block it.
pub fn inspect_audio(
    path: &Path,
    cover_max_side: u32,
) -> Result<(AudioMeta, Option<(u32, u32, Vec<u8>)>), WorkerError> {
    META.call_worker(0, 0, Some(path), HEAVY_TIMEOUT, |c| {
        c.inspect_audio_inner(path, cover_max_side)
    })
}

/// Reads PE metadata in the isolated worker on the metadata slot.
pub fn inspect_pe(path: &Path) -> Result<PeMeta, WorkerError> {
    META.call_worker(0, 0, Some(path), LIGHT_TIMEOUT, |c| c.inspect_pe_inner(path))
}

/// Reads a spreadsheet preview (`xlsx`, `xlsm`, `ods`, `xls`) in the isolated
/// worker on the render slot.
pub fn read_sheet(
    path: &Path,
    ext: &str,
    decimal_comma: bool,
    generation: u64,
) -> Result<SheetResult, WorkerError> {
    let (scope, generation) = resolve_worker_generation(generation);
    RENDER.call_worker(scope, generation, Some(path), HEAVY_TIMEOUT, |c| {
        c.read_sheet_inner(generation, path, ext, decimal_comma)
    })
}

pub fn code_highlight(text: &str, name: &str, ext: &str, dark: bool) -> Option<Vec<CodeSpan>> {
    // Highlighting is used by the preview pane and by diff views; it must not
    // be cancelled by `RENDER.latest_gen` from an unrelated preview change.
    run_with_scope(&RENDER, 0, 0, None, HEAVY_TIMEOUT, |c| c.code_highlight_inner(1, text, name, ext, dark))
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn worker_path() -> PathBuf {
        // The outcome, failure too, is kept: a failed build is not run again
        // by every following test (on a fresh CI machine that took hours).
        static PATH: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
        PATH.get_or_init(|| std::panic::catch_unwind(build_worker).map_err(|e| {
            e.downcast_ref::<&str>().map(|s| s.to_string())
                .or_else(|| e.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "building folderfox-preview-worker failed".into())
        }))
        .clone()
        .unwrap_or_else(|e| panic!("{e}"))
    }

    fn build_worker() -> PathBuf {
        {
            // When CI already built the worker in a dedicated step, reuse it directly
            // without spawning a nested `cargo build` that contends on the target lock.
            if let Some(val) = std::env::var_os("FOLDERFOX_PREBUILT_WORKER") {
                let explicit = PathBuf::from(&val);
                if explicit.is_file() {
                    return explicit;
                }
                if let Some(exe) = trusted_worker_path().filter(|p| p.is_file()) {
                    return exe;
                }
            }
            // Local dev runs: build so the binary next to the test exe cannot predate test hooks.
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
            let manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("crates/folderfox-preview-worker/Cargo.toml");
            let target_dir = std::env::var_os("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
            let out = Command::new(cargo)
                .arg("build")
                .arg("--manifest-path")
                .arg(&manifest)
                .arg("--target-dir")
                .arg(&target_dir)
                .args(["--locked", "--message-format=json"])
                .stderr(Stdio::inherit())
                .output()
                .expect("run cargo build");
            assert!(out.status.success(), "building folderfox-preview-worker failed");
            let text = String::from_utf8_lossy(&out.stdout);
            text.lines()
                .filter(|l| l.contains("\"name\":\"folderfox-preview-worker\""))
                .filter_map(|l| {
                    let rest = l.split("\"executable\":\"").nth(1)?;
                    Some(PathBuf::from(rest.split('"').next()?))
                })
                .next_back()
                .or_else(trusted_worker_path)
                .expect("worker executable path")
        }
    }

    fn slot_with_env(envs: &'static [(&'static str, &'static str)]) -> Slot {
        let exe = worker_path();
        Slot::new(Box::new(move || PreviewWorkerClient::spawn_with_env(&exe, envs)))
    }

    fn info(slot: &Slot, path: &Path, timeout: Duration) -> Result<usize, PreviewError> {
        slot.call(0, 0, Some(path), timeout, |c| c.pdf_info_inner(path).map(|(n, _)| n))
    }

    #[test]
    fn backoff_doubles_caps_and_resets() {
        let t0 = Instant::now();
        let mut b = Backoff::default();
        assert!(b.check(t0).is_ok());
        b.fail(t0);
        assert!(b.check(t0 + Duration::from_millis(900)).is_err());
        assert!(b.check(t0 + Duration::from_millis(1001)).is_ok());
        b.fail(t0);
        assert!(b.check(t0 + Duration::from_millis(1900)).is_err());
        assert!(b.check(t0 + Duration::from_millis(2001)).is_ok());
        for _ in 0..10 {
            b.fail(t0);
        }
        assert!(b.check(t0 + Duration::from_secs(29)).is_err());
        assert!(b.check(t0 + Duration::from_millis(30_001)).is_ok());
        b.success();
        assert!(b.check(t0).is_ok());
        b.fail(t0);
        assert!(b.check(t0 + Duration::from_millis(1001)).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn watchdog_kills_child_at_deadline_and_not_after_disarm() {
        let child = Command::new("sleep").arg("30").spawn().expect("spawn sleep");
        let child = Arc::new(Mutex::new(child));
        let start = Instant::now();
        let dog = Watchdog::arm(child.clone(), Duration::from_millis(200));
        let status = loop {
            let polled = child.lock().unwrap().try_wait().expect("try_wait");
            if let Some(st) = polled {
                break st;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "child was not killed");
            thread::sleep(Duration::from_millis(20));
        };
        assert!(!status.success());
        assert!(dog.unwrap().disarm());

        // Disarming before the deadline must not kill anything.
        let alive = Arc::new(Mutex::new(Command::new("sleep").arg("30").spawn().expect("spawn sleep")));
        let dog = Watchdog::arm(alive.clone(), Duration::from_secs(60)).unwrap();
        assert!(!dog.disarm());
        let mut c = alive.lock().unwrap();
        assert!(c.try_wait().expect("try_wait").is_none());
        let _ = c.kill();
        let _ = c.wait();
    }

    #[test]
    fn hung_worker_times_out_poisons_path_and_backs_off() {
        let slot = slot_with_env(&[("FOLDERFOX_WORKER_TEST_HANG", "1")]);
        let bad = Path::new("/nonexistent/hang-a.pdf");
        let start = Instant::now();
        assert_eq!(info(&slot, bad, Duration::from_millis(500)), Err(PreviewError::Timeout));
        assert!(start.elapsed() < Duration::from_secs(4), "took {:?}", start.elapsed());
        // Same path: refused for the session.
        assert_eq!(info(&slot, bad, Duration::from_millis(500)), Err(PreviewError::Poisoned));
        // Other path right away: backoff.
        let other = Path::new("/nonexistent/hang-b.pdf");
        assert!(matches!(info(&slot, other, Duration::from_millis(500)), Err(PreviewError::Backoff(_))));
        // After the backoff the slot respawns (and hangs again, proving respawn works).
        thread::sleep(Duration::from_millis(1100));
        assert_eq!(info(&slot, other, Duration::from_millis(500)), Err(PreviewError::Timeout));
    }

    #[test]
    fn crashing_worker_poisons_path() {
        let slot = slot_with_env(&[("FOLDERFOX_WORKER_TEST_CRASH", "1")]);
        let p = Path::new("/nonexistent/crash.pdf");
        assert!(matches!(info(&slot, p, Duration::from_secs(5)), Err(PreviewError::Worker(_))));
        assert_eq!(info(&slot, p, Duration::from_secs(5)), Err(PreviewError::Poisoned));
    }

    #[test]
    fn missing_worker_stays_unavailable_on_repeated_calls() {
        let slot = Slot::new(Box::new(|| {
            Err(SpawnError::Unavailable("folderfox-preview-worker binary not found alongside folderfox".into()))
        }));
        for attempt in 0..3 {
            let res = slot.call_worker(0, 0, None, Duration::from_secs(1), |_| Ok::<(), CallError>(()));
            assert_eq!(res, Err(WorkerError::Unavailable), "attempt {attempt}");
        }
        let res = slot.call(0, 0, None, Duration::from_secs(1), |_| Ok::<(), CallError>(()));
        assert!(matches!(res, Err(PreviewError::Worker(_))), "{res:?}");
    }

    #[test]
    fn failed_spawn_or_handshake_is_crash_never_unavailable() {
        let slot = Slot::new(Box::new(|| {
            Err(SpawnError::Failed("preview worker handshake timed out".into()))
        }));
        assert_eq!(
            slot.call_worker(0, 0, None, Duration::from_secs(1), |_| Ok::<(), CallError>(())),
            Err(WorkerError::Crash)
        );
        // Backoff after a hard spawn failure must still report Crash, never Unavailable.
        assert_eq!(
            slot.call_worker(0, 0, None, Duration::from_secs(1), |_| Ok::<(), CallError>(())),
            Err(WorkerError::Crash)
        );
    }

    #[test]
    fn healthy_worker_domain_error_does_not_poison_or_back_off() {
        let slot = slot_with_env(&[]);
        let p = Path::new("/nonexistent/missing.pdf");
        assert!(matches!(info(&slot, p, Duration::from_secs(5)), Err(PreviewError::Worker(_))));
        assert!(matches!(info(&slot, p, Duration::from_secs(5)), Err(PreviewError::Worker(_))));
    }

    #[test]
    fn rewritten_file_stops_being_poisoned() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.pdf");
        std::fs::write(&path, b"first version").unwrap();
        let mut health = Health::default();
        let stamp = poison_stamp(&path);
        health.poisoned.insert(path.clone(), stamp);
        assert!(health.is_poisoned(&path));
        // An unchanged file stays refused.
        assert_eq!(health.poisoned.get(&path), Some(&stamp));

        // Rewriting the file with another size/mtime clears the poison.
        std::fs::write(&path, b"second, longer version").unwrap();
        assert_ne!(poison_stamp(&path), stamp);
        assert!(!health.is_poisoned(&path));
        assert!(health.poisoned.is_empty());
    }

    #[test]
    fn stale_generation_is_dropped_within_same_scope_only() {
        let slot = slot_with_env(&[]);
        slot.register_scope(1);
        slot.register_scope(2);
        assert_eq!(slot.call(1, 5, None, Duration::from_secs(5), |_| Ok(())), Ok(()));
        assert_eq!(slot.call(1, 3, None, Duration::from_secs(5), |_| Ok(())), Err(PreviewError::Stale));
        assert_eq!(slot.call(1, 5, None, Duration::from_secs(5), |_| Ok(())), Ok(()));
        // Another preview scope is unaffected by scope 1's higher generation.
        assert_eq!(slot.call(2, 1, None, Duration::from_secs(5), |_| Ok(())), Ok(()));
        assert_eq!(slot.call(0, 0, None, Duration::from_secs(5), |_| Ok(())), Ok(()));
        slot.drop_scope(1);
        // Late calls for a dropped scope fail as Stale and never recreate the entry.
        assert_eq!(slot.call(1, 6, None, Duration::from_secs(5), |_| Ok(())), Err(PreviewError::Stale));
        assert!(!slot.latest_by_scope.lock().unwrap().contains_key(&1));
        slot.drop_scope(2);
    }

    #[test]
    fn metadata_slot_answers_while_render_slot_is_hung() {
        let render = Arc::new(slot_with_env(&[("FOLDERFOX_WORKER_TEST_HANG", "1")]));
        let meta = slot_with_env(&[]);
        let r = render.clone();
        let hung = thread::spawn(move || info(&r, Path::new("/nonexistent/big.pdf"), Duration::from_secs(2)));
        thread::sleep(Duration::from_millis(300));
        let start = Instant::now();
        let res = info(&meta, Path::new("/nonexistent/meta.pdf"), Duration::from_secs(3));
        assert!(matches!(res, Err(PreviewError::Worker(_))), "{res:?}");
        assert!(start.elapsed() < Duration::from_millis(1500), "meta blocked {:?}", start.elapsed());
        assert_eq!(hung.join().unwrap(), Err(PreviewError::Timeout));
    }

    #[test]
    fn thumb_slot_routes_and_answers_while_render_slot_is_hung() {
        let render = Arc::new(slot_with_env(&[("FOLDERFOX_WORKER_TEST_HANG", "1")]));
        let thumb = Arc::new(slot_with_env(&[]));
        let r = render.clone();
        let hung = thread::spawn(move || info(&r, Path::new("/nonexistent/big.pdf"), Duration::from_secs(2)));
        thread::sleep(Duration::from_millis(300));
        let start = Instant::now();
        let res = with_thumb_slot(|| {
            let (target, routed) = effective_slot(&render, &render, &thumb);
            assert!(routed, "with_thumb_slot must divert RENDER calls to THUMB");
            info(target, Path::new("/nonexistent/thumb.pdf"), Duration::from_secs(3))
        });
        assert!(matches!(res, Err(PreviewError::Worker(_))), "{res:?}");
        assert!(start.elapsed() < Duration::from_millis(1500), "thumb blocked {:?}", start.elapsed());
        assert!(!IN_THUMB_SLOT.with(std::cell::Cell::get), "IN_THUMB_SLOT must reset after return");
        assert_eq!(hung.join().unwrap(), Err(PreviewError::Timeout));
    }

    #[test]
    fn extract_pdf_text_cancellable_returns_immediately_when_cancelled() {
        let cancel = AtomicBool::new(true);
        let start = Instant::now();
        let res = extract_pdf_text_cancellable(Path::new("/nonexistent/cancel.pdf"), 4096, &cancel);
        assert_eq!(res, Err(PreviewError::Stale));
        assert!(start.elapsed() < Duration::from_millis(200), "cancelled call blocked: {:?}", start.elapsed());

        // Use an isolated slot to prove a cancelled call never invokes the spawner,
        // without racing against parallel tests that share the global `META` slot.
        let spawned = Arc::new(AtomicBool::new(false));
        let spawned_flag = spawned.clone();
        let slot = Slot::new(Box::new(move || {
            spawned_flag.store(true, Ordering::SeqCst);
            Err(SpawnError::Unavailable("must not spawn when cancelled".into()))
        }));
        let res: Result<(), PreviewError> = slot.call_with_cancel(
            0,
            0,
            Some(Path::new("/nonexistent/cancel.pdf")),
            LIGHT_TIMEOUT,
            Some(&cancel),
            |_| Ok(()),
        );
        assert_eq!(res, Err(PreviewError::Stale));
        assert!(!spawned.load(Ordering::SeqCst), "cancelled call must not spawn a preview worker");
    }
}
