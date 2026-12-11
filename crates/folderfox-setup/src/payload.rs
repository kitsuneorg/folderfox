//! The embedded release files: a flat zip made by CI.

use std::io::{Cursor, Read};
use std::path::Path;

/// Empty without `FOLDERFOX_SETUP_PAYLOAD` at build time (demo mode).
static PAYLOAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/payload.zip"));

pub fn embedded() -> &'static [u8] {
    PAYLOAD
}

/// A safe flat file name: no separators, no `..`, not empty.
pub fn is_flat_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':', '\0'])
}

/// `(name, uncompressed size)` of every file. Directories and unsafe names are skipped.
pub fn list(bytes: &[u8]) -> Result<Vec<(String, u64)>, String> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for i in 0..zip.len() {
        let f = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = f.name().map_err(|e| e.to_string())?.into_owned();
        if f.is_file() && is_flat_name(&name) {
            out.push((name, f.size()));
        }
    }
    Ok(out)
}

/// Unpacks the files accepted by `want` into `dest`. `progress(name, bytes_of_this_file_done)`
/// is called per chunk; returning `false` cancels.
pub fn extract(
    bytes: &[u8],
    dest: &Path,
    want: &dyn Fn(&str) -> bool,
    progress: &mut dyn FnMut(&str, u64) -> bool,
) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = f.name().map_err(|e| e.to_string())?.into_owned();
        if !f.is_file() || !is_flat_name(&name) || !want(&name) {
            continue;
        }
        let mut out = std::fs::File::create(dest.join(&name)).map_err(|e| format!("{name}: {e}"))?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut done = 0u64;
        loop {
            let n = f.read(&mut buf).map_err(|e| format!("{name}: {e}"))?;
            if n == 0 {
                break;
            }
            std::io::Write::write_all(&mut out, &buf[..n]).map_err(|e| format!("{name}: {e}"))?;
            done += n as u64;
            if !progress(&name, done) {
                return Err("cancelled".into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn sample() -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        for (n, c) in [("folderfox.exe", "MZ-data"), ("libmpv-2.dll", "mpv"), ("../evil", "x"), ("sub/a", "y")] {
            w.start_file(n, opts).unwrap();
            w.write_all(c.as_bytes()).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn lists_only_flat_files() {
        let l = list(&sample()).unwrap();
        assert_eq!(l, [("folderfox.exe".to_string(), 7), ("libmpv-2.dll".to_string(), 3)]);
        assert!(list(&[]).unwrap().is_empty());
    }

    #[test]
    fn extracts_wanted_files_and_can_cancel() {
        let dir = std::env::temp_dir().join(format!("folderfox-setup-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut seen = 0u64;
        extract(&sample(), &dir, &|n| n != "libmpv-2.dll", &mut |_, d| {
            seen = d;
            true
        })
        .unwrap();
        assert_eq!(std::fs::read(dir.join("folderfox.exe")).unwrap(), b"MZ-data");
        assert!(!dir.join("libmpv-2.dll").exists());
        assert_eq!(seen, 7);
        assert!(extract(&sample(), &dir, &|_| true, &mut |_, _| false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flat_names() {
        assert!(is_flat_name("a.dll"));
        assert!(!is_flat_name("..\\a") && !is_flat_name("a/b") && !is_flat_name("") && !is_flat_name("C:x"));
    }
}
