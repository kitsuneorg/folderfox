//! 7-Zip (`.7z`) listing and streaming extraction backed by `sevenz-rust2`.

use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::ArchiveItem;

/// Windows FILETIME (100 ns ticks since 1601-01-01) → `SystemTime`.
fn filetime_to_system(ft: u64) -> Option<SystemTime> {
    const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
    let secs = ft / 10_000_000;
    let nanos = ((ft % 10_000_000) * 100) as u32;
    secs.checked_sub(EPOCH_DIFF_SECS)
        .map(|s| UNIX_EPOCH + Duration::new(s, nanos))
}

/// Lists all entries in a `.7z` archive.
pub fn list(arc: &Path) -> Result<Vec<ArchiveItem>, String> {
    let a = sevenz_rust2::Archive::open(arc).map_err(|e| e.to_string())?;
    Ok(a.files
        .iter()
        .map(|f| ArchiveItem {
            path: f.name.clone(),
            is_dir: f.is_directory,
            size: f.size,
            modified: filetime_to_system(u64::from(f.last_modified_date)),
            encrypted: false,
        })
        .collect())
}

/// Streams entries of a `.7z` archive through `on_entry(name, is_dir, reader)`.
/// Returning `Err(msg)` from `on_entry` aborts extraction and propagates `msg`.
pub fn for_each_entry<F>(
    arc: &Path,
    password: Option<&str>,
    mut on_entry: F,
) -> Result<(), String>
where
    F: FnMut(&str, bool, &mut dyn io::Read) -> Result<(), String>,
{
    let pw = password
        .map(sevenz_rust2::Password::from)
        .unwrap_or_else(sevenz_rust2::Password::empty);
    let mut reader = sevenz_rust2::ArchiveReader::open(arc, pw).map_err(|e| e.to_string())?;
    let mut failure = None;
    reader
        .for_each_entries(|entry, data| {
            if let Err(e) = on_entry(&entry.name, entry.is_directory, data) {
                failure = Some(e);
                return Ok(false);
            }
            Ok(true)
        })
        .map_err(|e| e.to_string())?;
    if let Some(e) = failure {
        return Err(e);
    }
    Ok(())
}
