//! Safe path probing off the UI thread.
//!
//! Calling `Path::is_dir` / `Path::exists` directly on the UI thread can stall
//! for 20+ seconds on sleeping SMB shares or disconnected mapped drives.
//! These helpers run the filesystem check on a detached helper thread with a
//! strict time bound.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

/// Checks `path.is_dir()` off the caller's thread with a strict timeout.
/// Returns `None` if the filesystem did not respond within `limit`.
#[allow(dead_code)]
pub fn is_dir_bounded(path: PathBuf, limit: Duration) -> Option<bool> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        #[cfg(windows)]
        if !folderfox_win::netprobe::path_reachable(&path) {
            let _ = tx.send(false);
            return;
        }
        let _ = tx.send(path.is_dir());
    });
    rx.recv_timeout(limit).ok()
}

/// Checks `path.exists()` off the caller's thread with a strict timeout.
#[allow(dead_code)]
pub fn exists_bounded(path: PathBuf, limit: Duration) -> Option<bool> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        #[cfg(windows)]
        if !folderfox_win::netprobe::path_reachable(&path) {
            let _ = tx.send(false);
            return;
        }
        let _ = tx.send(path.exists());
    });
    rx.recv_timeout(limit).ok()
}
