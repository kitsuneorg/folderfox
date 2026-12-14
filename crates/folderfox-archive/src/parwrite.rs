//! Parallel writer pool for extracting many small files quickly.
//!
//! On Windows, Defender scans each file on `CloseHandle`, serializing single-threaded
//! archive extraction. Handing small files (<= 4 MiB) to a bounded worker pool
//! cuts extraction time of 10k-file archives dramatically.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::SystemTime;

const BUDGET: u64 = 64 << 20;

struct Job {
    target: PathBuf,
    data: Vec<u8>,
    mtime: Option<SystemTime>,
}

#[derive(Default)]
struct Shared {
    failed: AtomicBool,
    stop: AtomicBool,
    error: Mutex<Option<String>>,
    queued: Mutex<u64>,
    room: Condvar,
    dirs: Mutex<HashSet<PathBuf>>,
}

pub struct ParWriter {
    tx: Option<SyncSender<Job>>,
    threads: Vec<std::thread::JoinHandle<()>>,
    sh: Arc<Shared>,
}

impl ParWriter {
    pub fn new() -> Self {
        let n = std::thread::available_parallelism()
            .map_or(8, |c| c.get() * 2)
            .clamp(4, 24);
        let sh = Arc::new(Shared::default());
        let (tx, rx) = sync_channel::<Job>(1024);
        let rx = Arc::new(Mutex::new(rx));
        let threads: Vec<_> = (0..n)
            .filter_map(|i| {
                let (rx, sh) = (rx.clone(), sh.clone());
                std::thread::Builder::new()
                    .name(format!("folderfox-unpack-{i}"))
                    .spawn(move || worker(&rx, &sh))
                    .ok()
            })
            .collect();
        if threads.is_empty() {
            *sh.error.lock().unwrap_or_else(|e| e.into_inner()) =
                Some("не удалось запустить потоки распаковки".into());
            sh.failed.store(true, Ordering::Relaxed);
        }
        Self { tx: Some(tx), threads, sh }
    }

    pub fn submit(&self, target: PathBuf, data: Vec<u8>, mtime: Option<SystemTime>) -> Result<(), String> {
        self.check()?;
        let len = data.len() as u64;
        {
            let mut q = self.sh.queued.lock().unwrap_or_else(|e| e.into_inner());
            while *q > 0 && *q + len > BUDGET && !self.sh.failed.load(Ordering::Relaxed) {
                q = self.sh.room.wait(q).unwrap_or_else(|e| e.into_inner());
            }
            *q += len;
        }
        self.check()?;
        if let Some(tx) = &self.tx {
            tx.send(Job { target, data, mtime })
                .map_err(|_| "поток распаковки остановлен".to_string())?;
        }
        Ok(())
    }

    fn check(&self) -> Result<(), String> {
        if self.sh.failed.load(Ordering::Relaxed) {
            return Err(self
                .sh
                .error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap_or_else(|| "ошибка записи при распаковке".into()));
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<(), String> {
        self.tx.take();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        self.check()
    }
}

impl Default for ParWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ParWriter {
    fn drop(&mut self) {
        self.sh.stop.store(true, Ordering::Relaxed);
        self.tx.take();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn worker(rx: &Mutex<Receiver<Job>>, sh: &Shared) {
    loop {
        let job = match rx.lock().unwrap_or_else(|e| e.into_inner()).recv() {
            Ok(j) => j,
            Err(_) => return,
        };
        let n = job.data.len() as u64;
        if !sh.stop.load(Ordering::Relaxed)
            && !sh.failed.load(Ordering::Relaxed)
            && let Err(e) = write_file(&job.target, &job.data, job.mtime, &sh.dirs)
        {
            *sh.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
            sh.failed.store(true, Ordering::Relaxed);
        }
        let mut q = sh.queued.lock().unwrap_or_else(|e| e.into_inner());
        *q = q.saturating_sub(n);
        sh.room.notify_all();
    }
}

fn write_file(
    target: &Path,
    data: &[u8],
    mtime: Option<SystemTime>,
    dirs: &Mutex<HashSet<PathBuf>>,
) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        let need = !dirs.lock().unwrap_or_else(|e| e.into_inner()).contains(parent);
        if need {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            dirs.lock().unwrap_or_else(|e| e.into_inner()).insert(parent.to_path_buf());
        }
    }
    if let Ok(m) = std::fs::symlink_metadata(target)
        && m.file_type().is_symlink()
    {
        return Err(format!("невозможно перезаписать символическую ссылку: {}", target.display()));
    }
    let (mut f, _) = crate::create_new_unique(target).map_err(|e| e.to_string())?;
    f.write_all(data).map_err(|e| e.to_string())?;
    if let Some(t) = mtime {
        let _ = f.set_modified(t);
    }
    Ok(())
}
