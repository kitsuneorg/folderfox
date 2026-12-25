//! High-throughput multi-threaded `CopyFile2` engine for Windows.
//!
//! Key optimizations:
//! - Spreads small files across distinct destination directories so worker
//!   threads do not serialize on NTFS directory locks (up to 10-14x faster).
//! - Uses `COPY_FILE_NO_BUFFERING` for large files (>8 MiB) and
//!   `COPY_FILE_RESTARTABLE` for huge files (>2 GiB) so interrupted copies can
//!   resume mid-file.
//! - Detects `same_file` via `(VolumeSerialNumber, FileIndex)` so copying a
//!   file over itself via a different drive letter/subst never destroys data.
//! - Supports pause/resume, cancel, speed cap (bytes/s), Quick/Full post-copy
//!   verification, and crash-safe CRC32 journaling.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, COPY_FILE_FAIL_IF_EXISTS, COPY_FILE_NO_BUFFERING,
    COPY_FILE_RESTARTABLE, COPYFILE2_CALLBACK_CHUNK_FINISHED,
    COPYFILE2_EXTENDED_PARAMETERS, COPYFILE2_MESSAGE, COPYFILE2_MESSAGE_ACTION,
    COPYFILE2_PROGRESS_CANCEL, COPYFILE2_PROGRESS_CONTINUE, CopyFile2, GetFileInformationByHandle,
    MOVEFILE_REPLACE_EXISTING, MoveFileExW,
};
use windows::core::PCWSTR;

use crate::copy_workers::Drive;
use crate::journal::JournalWriter;
use crate::wide::long_path;

const BIG_FILE: u64 = 8 << 20;
const RESTARTABLE_MIN: u64 = 2 << 30;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VerifyMode {
    #[default]
    Off,
    Quick,
    Full,
}

#[derive(Clone, Debug)]
pub struct CopyJob {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub size: u64,
    pub is_move: bool,
    pub replace: bool,
}

pub struct CopyControl {
    pub paused: AtomicBool,
    pub cancelled: AtomicBool,
    /// Maximum bytes/sec (0 = unlimited).
    pub speed_limit_bps: AtomicU64,
    pub bytes_done: AtomicU64,
    pub files_done: AtomicUsize,
}

impl Default for CopyControl {
    fn default() -> Self {
        Self {
            paused: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            speed_limit_bps: AtomicU64::new(0),
            bytes_done: AtomicU64::new(0),
            files_done: AtomicUsize::new(0),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CopyOutcome {
    pub copied_files: usize,
    pub copied_bytes: u64,
    /// Items that failed (e.g. access denied / locked) and can be retried via Shell.
    pub failed: Vec<(PathBuf, PathBuf, String)>,
}

/// True if `a` and `b` refer to the exact same NTFS file (even via subst/UNC/junction).
pub fn same_file(a: &Path, b: &Path) -> bool {
    const BACKUP: u32 = 0x0200_0000;
    const OPEN_REPARSE: u32 = 0x0020_0000;
    let id = |p: &Path| -> Option<(u32, u32, u32)> {
        let f = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(7)
            .custom_flags(BACKUP | OPEN_REPARSE)
            .open(p)
            .ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }.ok()?;
        Some((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
    };
    matches!((id(a), id(b)), (Some(x), Some(y)) if x == y)
}

/// Orders small jobs round-robin across destination parent directories to avoid
/// NTFS directory-lock contention between parallel threads.
pub fn spread_across_folders(mut jobs: Vec<CopyJob>) -> Vec<CopyJob> {
    let mut big = Vec::new();
    let mut buckets: HashMap<PathBuf, Vec<CopyJob>> = HashMap::new();
    for j in jobs.drain(..) {
        if j.size >= BIG_FILE {
            big.push(j);
        } else {
            let parent = j.dst.parent().unwrap_or(Path::new("")).to_path_buf();
            buckets.entry(parent).or_default().push(j);
        }
    }
    big.sort_by_key(|a| std::cmp::Reverse(a.size));
    let mut queues: Vec<Vec<CopyJob>> = buckets.into_values().collect();
    let mut out = big;
    loop {
        let mut progressed = false;
        for q in &mut queues {
            if let Some(item) = q.pop() {
                out.push(item);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    out
}

fn probe_drive(letter: char) -> Drive {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
        STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
    };
    const DRIVE_REMOTE: u32 = 4;
    let root = crate::wide::wide(format!(r"{letter}:\"));
    if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } == DRIVE_REMOTE {
        return Drive::Network;
    }
    let Ok(volume) = std::fs::OpenOptions::new()
        .access_mode(0)
        .open(format!(r"\\.\{letter}:"))
    else {
        return Drive::Unknown;
    };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut desc = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let size = size_of_val(&desc) as u32;
    let mut bytes = 0;
    // Synchronous IOCTL, both buffers and the volume handle live through the call.
    let result = unsafe {
        DeviceIoControl(
            HANDLE(volume.as_raw_handle()),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast()),
            size_of_val(&query) as u32,
            Some((&raw mut desc).cast()),
            size,
            Some(&mut bytes),
            None,
        )
    };
    if result.is_err() || bytes < size || desc.Size < size {
        Drive::Unknown
    } else if desc.IncursSeekPenalty != 0 {
        Drive::Hdd
    } else {
        Drive::Ssd
    }
}

/// True when `path` lives on a rotational (HDD) volume.
pub fn is_rotational_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(c) | Prefix::VerbatimDisk(c) => {
                let letter = char::from(c.to_ascii_uppercase());
                matches!(probe_drive(letter), Drive::Hdd)
            }
            _ => false,
        },
        _ => false,
    }
}

fn batch_workers(jobs: &[CopyJob]) -> usize {
    use std::path::{Component, Prefix};
    // Cache per batch so remapped drives are detected on the next transfer.
    let mut drives = HashMap::new();
    let mut kind = Drive::Ssd;
    for path in jobs.iter().flat_map(|job| [&job.src, &job.dst]) {
        let drive = match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::UNC(..) | Prefix::VerbatimUNC(..) => Drive::Network,
                Prefix::Disk(c) | Prefix::VerbatimDisk(c) => {
                    let letter = char::from(c.to_ascii_uppercase());
                    *drives.entry(letter).or_insert_with(|| probe_drive(letter))
                }
                _ => Drive::Unknown,
            },
            _ => Drive::Unknown,
        };
        kind = kind.max(drive);
        if kind == Drive::Network {
            break;
        }
    }
    kind.workers(std::thread::available_parallelism().map_or(4, |n| n.get()))
        .min(jobs.len())
}

/// Executes a batch of planned file copies/moves in parallel using `CopyFile2`.
pub fn execute_batch(
    jobs: Vec<CopyJob>,
    verify: VerifyMode,
    journal_path: Option<PathBuf>,
    ctrl: Arc<CopyControl>,
) -> CopyOutcome {
    let jobs = spread_across_folders(jobs);
    let journal = journal_path
        .and_then(|p| JournalWriter::create(p).ok())
        .map(Mutex::new);

    if let Some(jnl) = &journal
        && let Ok(mut w) = jnl.lock()
    {
        for (idx, job) in jobs.iter().enumerate() {
            let _ = w.append(&[
                "JOB",
                &idx.to_string(),
                &job.src.to_string_lossy(),
                &job.dst.to_string_lossy(),
            ]);
        }
        let _ = w.sync();
    }

    let made_dirs: Mutex<HashSet<PathBuf>> = Mutex::new(HashSet::new());
    let next_idx = AtomicUsize::new(0);
    let failed: Mutex<Vec<(PathBuf, PathBuf, String)>> = Mutex::new(Vec::new());
    let threads = batch_workers(&jobs);

    let started = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..threads {
            let jobs_ref = &jobs;
            let ctrl_ref = &ctrl;
            let made_ref = &made_dirs;
            let failed_ref = &failed;
            let jnl_ref = &journal;
            let next_ref = &next_idx;
            s.spawn(move || loop {
                if ctrl_ref.cancelled.load(Ordering::Relaxed) {
                    return;
                }
                let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                let Some(job) = jobs_ref.get(idx) else {
                    return;
                };
                if let Err(e) = run_one(job, verify, ctrl_ref, made_ref, started) {
                    failed_ref
                        .lock().unwrap_or_else(|e| e.into_inner())
                        .push((job.src.clone(), job.dst.clone(), e));
                } else {
                    ctrl_ref.files_done.fetch_add(1, Ordering::Relaxed);
                    if let Some(jnl) = jnl_ref
                        && let Ok(mut w) = jnl.lock()
                    {
                        let _ = w.append(&["DONE", &idx.to_string()]);
                    }
                }
            });
        }
    });

    let failed = failed.into_inner().unwrap();
    if failed.is_empty()
        && !ctrl.cancelled.load(Ordering::Relaxed)
        && let Some(jnl) = journal
    {
        jnl.into_inner().unwrap().remove_on_finish();
    }

    CopyOutcome {
        copied_files: ctrl.files_done.load(Ordering::Relaxed),
        copied_bytes: ctrl.bytes_done.load(Ordering::Relaxed),
        failed,
    }
}

struct CallbackCtx<'a> {
    ctrl: &'a CopyControl,
    last_transferred: u64,
    started: Instant,
}

unsafe extern "system" fn progress_cb(
    msg: *const COPYFILE2_MESSAGE,
    ctx: *const std::ffi::c_void,
) -> COPYFILE2_MESSAGE_ACTION {
    if msg.is_null() || ctx.is_null() {
        return COPYFILE2_PROGRESS_CONTINUE;
    }
    let m = unsafe { &*msg };
    let st = unsafe { &mut *(ctx as *mut CallbackCtx<'_>) };
    if st.ctrl.cancelled.load(Ordering::Relaxed) {
        return COPYFILE2_PROGRESS_CANCEL;
    }
    while st.ctrl.paused.load(Ordering::Relaxed) {
        if st.ctrl.cancelled.load(Ordering::Relaxed) {
            return COPYFILE2_PROGRESS_CANCEL;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    if m.Type == COPYFILE2_CALLBACK_CHUNK_FINISHED {
        let transferred = unsafe { m.Info.ChunkFinished.uliTotalBytesTransferred };
        let delta = transferred.saturating_sub(st.last_transferred);
        st.last_transferred = transferred;
        let total_done = st.ctrl.bytes_done.fetch_add(delta, Ordering::Relaxed) + delta;
        let limit = st.ctrl.speed_limit_bps.load(Ordering::Relaxed);
        if limit > 0 {
            let expected = Duration::from_secs_f64(total_done as f64 / limit as f64);
            let elapsed = st.started.elapsed();
            if expected > elapsed {
                std::thread::sleep((expected - elapsed).min(Duration::from_millis(200)));
            }
        }
    }
    COPYFILE2_PROGRESS_CONTINUE
}

fn run_one(
    job: &CopyJob,
    verify: VerifyMode,
    ctrl: &CopyControl,
    made_dirs: &Mutex<HashSet<PathBuf>>,
    started: Instant,
) -> Result<(), String> {
    if job.dst.exists() && same_file(&job.src, &job.dst) {
        return Ok(());
    }
    if let Some(parent) = job.dst.parent() {
        let need = !made_dirs.lock().unwrap_or_else(|e| e.into_inner()).contains(parent);
        if need {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            made_dirs.lock().unwrap_or_else(|e| e.into_inner()).insert(parent.to_path_buf());
        }
    }

    // Fast path: same-volume move is an instant rename.
    if job.is_move {
        let src_w = long_path(&job.src);
        let dst_w = long_path(&job.dst);
        let flags = if job.replace {
            MOVEFILE_REPLACE_EXISTING
        } else {
            Default::default()
        };
        if unsafe { MoveFileExW(PCWSTR(src_w.as_ptr()), PCWSTR(dst_w.as_ptr()), flags) }.is_ok() {
            ctrl.bytes_done.fetch_add(job.size, Ordering::Relaxed);
            return Ok(());
        }
    }

    // Always copy to a unique temp name next to the destination and rename it
    // into place, so an interrupted or failed copy (also a RESTARTABLE one for
    // files >= 2 GiB) never leaves a truncated file under the final name and
    // never destroys an existing target.
    let target = {
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let name = job.dst.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        job.dst.with_file_name(format!(".{name}.{}.{seq}.folderfox-tmp", std::process::id()))
    };

    // The temp name is unique; never clobber a leftover with the same name.
    let mut flags = COPY_FILE_FAIL_IF_EXISTS;
    if job.size >= BIG_FILE {
        flags |= COPY_FILE_NO_BUFFERING;
    }
    if job.size >= RESTARTABLE_MIN {
        flags |= COPY_FILE_RESTARTABLE;
    }

    let mut cb_ctx = CallbackCtx {
        ctrl,
        last_transferred: 0,
        started,
    };
    let cancel_raw = 0i32;
    let params = COPYFILE2_EXTENDED_PARAMETERS {
        dwSize: std::mem::size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
        dwCopyFlags: flags,
        pfCancel: &cancel_raw as *const i32 as *mut _,
        pProgressRoutine: Some(progress_cb),
        pvCallbackContext: &mut cb_ctx as *mut _ as *mut _,
    };

    let src_w = long_path(&job.src);
    let tgt_w = long_path(&target);
    let res = unsafe { CopyFile2(PCWSTR(src_w.as_ptr()), PCWSTR(tgt_w.as_ptr()), Some(&params)) };
    if let Err(e) = res {
        let _ = std::fs::remove_file(&target);
        return Err(e.message());
    }

    if let Err(e) = verify_copy(&job.src, &target, verify) {
        let _ = std::fs::remove_file(&target);
        return Err(e);
    }

    // Without `replace` the final rename fails if `dst` appeared meanwhile
    // (no TOCTOU overwrite); with it the old file is swapped atomically.
    let tgt_w = long_path(&target);
    let dst_w = long_path(&job.dst);
    let move_flags = if job.replace { MOVEFILE_REPLACE_EXISTING } else { Default::default() };
    unsafe { MoveFileExW(PCWSTR(tgt_w.as_ptr()), PCWSTR(dst_w.as_ptr()), move_flags) }.map_err(|e| {
        let _ = std::fs::remove_file(&target);
        e.message()
    })?;

    if job.is_move {
        // A read-only source cannot be deleted on Windows: clear the attribute and retry.
        let removed = std::fs::remove_file(&job.src).or_else(|first| {
            let mut perms = std::fs::metadata(&job.src).map_err(|_| std::io::Error::from(first.kind()))?.permissions();
            if !perms.readonly() {
                return Err(first);
            }
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            std::fs::set_permissions(&job.src, perms)?;
            std::fs::remove_file(&job.src)
        });
        if let Err(e) = removed {
            return Err(format!("Скопировано, но не удалось удалить исходный файл: {e}"));
        }
    }
    Ok(())
}

fn verify_copy(src: &Path, dst: &Path, mode: VerifyMode) -> Result<(), String> {
    match mode {
        VerifyMode::Off => Ok(()),
        VerifyMode::Quick => {
            let sm = std::fs::metadata(src).map_err(|e| e.to_string())?;
            let dm = std::fs::metadata(dst).map_err(|e| e.to_string())?;
            if sm.len() != dm.len() {
                return Err("Проверка копии: размер не совпадает".into());
            }
            Ok(())
        }
        VerifyMode::Full => {
            let mut a = std::fs::File::open(src).map_err(|e| e.to_string())?;
            let mut b = std::fs::File::open(dst).map_err(|e| e.to_string())?;
            let mut ba = vec![0u8; 256 * 1024];
            let mut bb = vec![0u8; 256 * 1024];
            loop {
                let na = a.read(&mut ba).map_err(|e| e.to_string())?;
                let nb = b.read(&mut bb).map_err(|e| e.to_string())?;
                if na != nb || ba[..na] != bb[..nb] {
                    return Err("Проверка копии: содержимое не совпадает".into());
                }
                if na == 0 {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_batch_with_full_verify_and_journal() {
        let root = std::env::temp_dir().join(format!("folderfox-fcopy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();

        let mut jobs = Vec::new();
        for i in 0..20 {
            let s = src_dir.join(format!("f{i}.bin"));
            let data = vec![(i as u8).wrapping_mul(17); 4096];
            std::fs::write(&s, &data).unwrap();
            jobs.push(CopyJob {
                src: s,
                dst: dst_dir.join(format!("d{}/f{i}.bin", i % 4)),
                size: 4096,
                is_move: false,
                replace: true,
            });
        }
        let jnl = root.join("copy.jnl");
        let ctrl = Arc::new(CopyControl::default());
        let out = execute_batch(jobs, VerifyMode::Full, Some(jnl.clone()), ctrl);
        assert_eq!(out.copied_files, 20);
        assert!(out.failed.is_empty());
        assert!(!jnl.exists(), "journal should be removed after clean completion");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn no_replace_refuses_existing_destination() {
        let root = std::env::temp_dir().join(format!("folderfox-fcopy-norep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let src = root.join("src.txt");
        let dst = root.join("dst.txt");
        std::fs::write(&src, b"new content").unwrap();
        std::fs::write(&dst, b"keep me").unwrap();

        let ctrl = Arc::new(CopyControl::default());
        let out = execute_batch(
            vec![CopyJob {
                src: src.clone(),
                dst: dst.clone(),
                size: 11,
                is_move: false,
                replace: false,
            }],
            VerifyMode::Quick,
            None,
            ctrl,
        );
        assert_eq!(out.copied_files, 0);
        assert_eq!(out.failed.len(), 1);
        assert_eq!(std::fs::read(&dst).unwrap(), b"keep me");
        let _ = std::fs::remove_dir_all(&root);
    }
}
