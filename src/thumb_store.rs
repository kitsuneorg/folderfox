//! Bounded thumbnail RAM LRU + disk cache quota pruner (`FEN-030.1`).
//!
//! Wraps `folderfox_core::thumbcache::ByteLruCache` with a 64 MiB default RAM
//! budget and provides a safe disk-cache quota pruner that deletes oldest files
//! first without touching anything outside the dedicated cache directory.

use std::path::Path;
use std::sync::Mutex;
use std::time::SystemTime;

use folderfox_core::thumbcache::{ByteLruCache, ThumbKey};

/// Default RAM budget for decoded thumbnails (64 MiB).
pub const DEFAULT_RAM_BUDGET_BYTES: usize = 64 * 1024 * 1024;
/// Default disk cache quota (256 MiB).
#[allow(dead_code)]
pub const DEFAULT_DISK_QUOTA_BYTES: u64 = 256 * 1024 * 1024;

#[allow(dead_code)]
pub struct ThumbBlob {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

static RAM_CACHE: std::sync::LazyLock<Mutex<ByteLruCache<ThumbBlob>>> =
    std::sync::LazyLock::new(|| Mutex::new(ByteLruCache::new(DEFAULT_RAM_BUDGET_BYTES)));

#[allow(dead_code)]
pub fn ram_get(key: &ThumbKey) -> Option<(u32, u32, Vec<u8>)> {
    let mut g = RAM_CACHE.lock().ok()?;
    g.get(key).map(|b| (b.width, b.height, b.bgra.clone()))
}

#[allow(dead_code)]
pub fn ram_insert(key: ThumbKey, width: u32, height: u32, bgra: Vec<u8>) {
    let bytes = bgra.len();
    if let Ok(mut g) = RAM_CACHE.lock() {
        g.insert(key, ThumbBlob { width, height, bgra }, bytes);
    }
}

/// Evicts oldest files in `cache_dir` until total size is `<= max_bytes`.
/// Returns number of removed files.
#[allow(dead_code)]
pub fn prune_disk_cache(cache_dir: &Path, max_bytes: u64) -> usize {
    let Ok(rd) = std::fs::read_dir(cache_dir) else {
        return 0;
    };
    let mut files: Vec<(std::path::PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    for e in rd.flatten() {
        let p = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        total = total.saturating_add(len);
        files.push((p, len, mtime));
    }
    if total <= max_bytes {
        return 0;
    }
    files.sort_by_key(|(_, _, m)| *m);
    let mut removed = 0usize;
    for (p, len, _) in files {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total = total.saturating_sub(len);
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_cache_pruner_enforces_quota() {
        let dir = std::env::temp_dir().join(format!("folderfox-tcache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..5 {
            std::fs::write(dir.join(format!("t{i}.bin")), vec![i as u8; 1024]).unwrap();
        }
        let removed = prune_disk_cache(&dir, 2500);
        assert!(removed >= 3);
        let remaining: u64 = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.metadata().ok().map(|m| m.len()))
            .sum();
        assert!(remaining <= 2500);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
