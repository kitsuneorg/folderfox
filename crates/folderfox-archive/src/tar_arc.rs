//! TAR archive reading, extraction, and creation (plain, `.gz`, `.zst`, `.xz`, `.bz2`)
//! inside `folderfox-archive` (`FEN-010`).

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::ArchiveItem;
use crate::streams::{Comp, compress_file, open_stream};

/// Lists file and directory entries inside a TAR (optionally compressed) archive.
pub fn list(arc: &Path, comp: Comp) -> Result<Vec<ArchiveItem>, String> {
    let mut ar = tar::Archive::new(open_stream(arc, comp)?);
    let mut out = Vec::new();
    for e in ar.entries().map_err(|e| e.to_string())? {
        let e = e.map_err(|e| e.to_string())?;
        let h = e.header();
        let et = h.entry_type();
        if !(et.is_file() || et.is_dir()) {
            continue;
        }
        let path = e.path().map_err(|e| e.to_string())?.to_string_lossy().into_owned();
        out.push(ArchiveItem {
            path,
            is_dir: et.is_dir(),
            size: h.size().unwrap_or(0),
            modified: h.mtime().ok().map(|t| UNIX_EPOCH + Duration::from_secs(t)),
            encrypted: false,
        });
    }
    Ok(out)
}

/// Streams every file/directory entry of a TAR archive into `f`.
pub fn for_each_entry<F>(arc: &Path, comp: Comp, mut f: F) -> Result<(), String>
where
    F: FnMut(&str, bool, &mut dyn io::Read) -> Result<(), String>,
{
    let mut ar = tar::Archive::new(open_stream(arc, comp)?);
    for e in ar.entries().map_err(|e| e.to_string())? {
        let mut e = e.map_err(|e| e.to_string())?;
        let et = e.header().entry_type();
        if !(et.is_file() || et.is_dir()) {
            continue;
        }
        let path = e.path().map_err(|e| e.to_string())?.to_string_lossy().into_owned();
        f(&path, et.is_dir(), &mut e)?;
    }
    Ok(())
}

/// The entry path as UTF-8, or an error when the entry cannot be copied
/// faithfully by a rewrite (non-UTF-8 name, GNU sparse data).
fn open_regular_nofollow(path: &Path, lmeta: &std::fs::Metadata) -> io::Result<(std::fs::File, std::fs::Metadata)> {
    let f = std::fs::File::open(path)?;
    let fmeta = f.metadata()?;
    if !fmeta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino() {
            return Err(io::Error::other("path changed during archive creation"));
        }
    }
    #[cfg(not(unix))]
    let _ = lmeta;
    Ok((f, fmeta))
}

fn rewritable_path<R: io::Read>(e: &tar::Entry<'_, R>) -> Result<String, String> {
    let raw = e.path_bytes();
    let Ok(path) = std::str::from_utf8(&raw) else {
        return Err(format!("Архив нельзя переписать: имя записи не в UTF-8 ({})", String::from_utf8_lossy(&raw)));
    };
    if e.header().entry_type() == tar::EntryType::GNUSparse {
        return Err(format!("Архив нельзя переписать: «{path}» — разреженный файл GNU tar"));
    }
    Ok(path.to_string())
}

/// Creates or appends to a TAR archive (compressing with `comp` when not `Plain`).
pub fn write_plan(
    arc: &Path,
    tmp: &Path,
    plain_tmp: &Path,
    comp: Comp,
    plan: &[(PathBuf, String)],
    level: u32,
) -> Result<(), String> {
    write_plan_observed(arc, tmp, plain_tmp, comp, plan, level, &crate::NoObserver).map(|_| ())
}

/// `write_plan` that reports the bytes and files of `plan` to `obs` and stops
/// with [`crate::CANCELLED`] when it asks to. Returns the temp file actually
/// created (it may carry a suffix when `tmp` was already taken). Entries
/// already in the archive are copied along without counting.
pub fn write_plan_observed(
    arc: &Path,
    tmp: &Path,
    plain_tmp: &Path,
    comp: Comp,
    plan: &[(PathBuf, String)],
    level: u32,
    obs: &dyn crate::Observer,
) -> Result<PathBuf, String> {
    let target = if comp == Comp::Plain { tmp } else { plain_tmp };
    let (out, actual_plain) = crate::create_new_unique(target).map_err(|e| e.to_string())?;
    let built = (move || -> Result<(), String> {
        let mut b = tar::Builder::new(io::BufWriter::new(out));
        b.follow_symlinks(false);
        let mut old = if arc.exists() {
            Some(tar::Archive::new(open_stream(arc, comp)?))
        } else {
            None
        };
        let entries = match old.as_mut() {
            Some(o) => Some(o.entries().map_err(|e| e.to_string())?),
            None => None,
        };
        for e in entries.into_iter().flatten() {
            let mut e = e.map_err(|e| e.to_string())?;
            let path = PathBuf::from(rewritable_path(&e)?);
            let mut h = e.header().clone();
            let kind = h.entry_type();
            if kind.is_symlink() || kind.is_hard_link() {
                let target = e.link_name().map_err(|e| e.to_string())?.unwrap_or_default().into_owned();
                b.append_link(&mut h, &path, &target).map_err(|e| e.to_string())?;
            } else {
                let mut r = crate::ObservedReader::new(&mut e, obs, false);
                b.append_data(&mut h, &path, &mut r).map_err(|e| e.to_string())?;
            }
        }
        for (src, name) in plan {
            if obs.cancelled() {
                return Err(crate::CANCELLED.into());
            }
            if let Some(dir) = name.strip_suffix('/') {
                let mut h = tar::Header::new_gnu();
                if let Ok(meta) = std::fs::metadata(src) {
                    h.set_metadata(&meta);
                }
                h.set_entry_type(tar::EntryType::Directory);
                h.set_size(0);
                b.append_data(&mut h, dir, io::empty()).map_err(|e| e.to_string())?;
            } else {
                let lmeta = std::fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
                if lmeta.file_type().is_symlink() {
                    let target = std::fs::read_link(src).map_err(|e| format!("{}: {e}", src.display()))?;
                    let mut h = tar::Header::new_gnu();
                    h.set_metadata(&lmeta);
                    h.set_entry_type(tar::EntryType::Symlink);
                    h.set_size(0);
                    obs.begin_file(name);
                    b.append_link(&mut h, name, &target).map_err(|e| format!("{}: {e}", src.display()))?;
                    obs.file_done();
                    continue;
                }
                let (f, meta) = open_regular_nofollow(src, &lmeta).map_err(|e| format!("{}: {e}", src.display()))?;
                let mut h = tar::Header::new_gnu();
                h.set_metadata(&meta);
                obs.begin_file(name);
                let mut r = crate::ObservedReader::new(f, obs, true);
                b.append_data(&mut h, name, &mut r).map_err(|e| format!("{}: {e}", src.display()))?;
                obs.file_done();
            }
        }
        let mut out = b.into_inner().map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        out.get_ref().sync_all().map_err(|e| e.to_string())
    })();
    if let Err(e) = built {
        let _ = std::fs::remove_file(&actual_plain);
        return Err(e);
    }
    if comp == Comp::Plain {
        return Ok(actual_plain);
    }
    let packed = compress_file(&actual_plain, tmp, comp, level);
    let _ = std::fs::remove_file(&actual_plain);
    packed
}

/// Rewrites `arc` into the new file `tmp` (compressed with `comp`, via
/// `plain_tmp` when not `Plain`): every entry goes through `edit` (keep, drop
/// or rename). Reports the bytes and files of the kept entries to `obs` and
/// stops with [`crate::CANCELLED`] when it asks to. Returns the temp file
/// actually created (it may carry a suffix when `tmp` was already taken).
pub fn rewrite_observed(
    arc: &Path,
    tmp: &Path,
    plain_tmp: &Path,
    comp: Comp,
    level: u32,
    edit: &dyn Fn(&str) -> crate::Edit,
    obs: &dyn crate::Observer,
) -> Result<PathBuf, String> {
    let target = if comp == Comp::Plain { tmp } else { plain_tmp };
    let (out, actual_plain) = crate::create_new_unique(target).map_err(|e| e.to_string())?;
    let built = (move || -> Result<(), String> {
        let mut b = tar::Builder::new(io::BufWriter::new(out));
        // Entries a `DropExtracted` removal leaves behind (links, specials),
        // and the folders above them, which must stay too.
        let mut left: Vec<String> = Vec::new();
        let mut pre = tar::Archive::new(open_stream(arc, comp)?);
        for e in pre.entries().map_err(|e| e.to_string())? {
            let e = e.map_err(|e| e.to_string())?;
            let et = e.header().entry_type();
            if et.is_file() || et.is_dir() {
                continue;
            }
            let path = rewritable_path(&e)?;
            if edit(&path) == crate::Edit::DropExtracted {
                left.push(path.trim_end_matches('/').to_string());
            }
        }
        let mut old = tar::Archive::new(open_stream(arc, comp)?);
        for e in old.entries().map_err(|e| e.to_string())? {
            if obs.cancelled() {
                return Err(crate::CANCELLED.into());
            }
            let mut e = e.map_err(|e| e.to_string())?;
            let path = rewritable_path(&e)?;
            let et = e.header().entry_type();
            let path = match edit(&path) {
                crate::Edit::Drop => continue,
                crate::Edit::DropExtracted => {
                    let dir = path.trim_end_matches('/');
                    let holds_left = et.is_dir() && left.iter().any(|l| l.strip_prefix(dir).is_some_and(|r| r.starts_with('/')));
                    if (et.is_file() || et.is_dir()) && !holds_left {
                        continue;
                    }
                    path
                }
                crate::Edit::Keep => path,
                crate::Edit::Rename(name) => name,
            };
            let mut h = e.header().clone();
            let kind = h.entry_type();
            if kind.is_symlink() || kind.is_hard_link() {
                let target = e.link_name().map_err(|e| e.to_string())?.unwrap_or_default().into_owned();
                b.append_link(&mut h, &path, &target).map_err(|e| e.to_string())?;
            } else {
                let counted = kind.is_file();
                let mut r = crate::ObservedReader::new(&mut e, obs, counted);
                b.append_data(&mut h, &path, &mut r).map_err(|e| e.to_string())?;
                if counted {
                    obs.file_done();
                }
            }
        }
        let mut out = b.into_inner().map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        out.get_ref().sync_all().map_err(|e| e.to_string())
    })();
    if let Err(e) = built {
        let _ = std::fs::remove_file(&actual_plain);
        return Err(e);
    }
    if comp == Comp::Plain {
        return Ok(actual_plain);
    }
    let packed = if obs.cancelled() {
        Err(crate::CANCELLED.to_string())
    } else {
        compress_file(&actual_plain, tmp, comp, level)
    };
    let _ = std::fs::remove_file(&actual_plain);
    packed
}

/// Writes an in-memory `.tar.gz` file from `(path, bytes)` entries.
pub fn write_tar_gz_memory(dest: &Path, entries: &[(&str, &[u8])]) -> io::Result<()> {
    let gz = flate2::write::GzEncoder::new(std::fs::File::create(dest)?, flate2::Compression::default());
    let mut t = tar::Builder::new(gz);
    for (name, body) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        t.append_data(&mut h, *name, *body)?;
    }
    t.into_inner()?.finish()?;
    Ok(())
}

/// Writes an in-memory `.tar` byte buffer from `(path, bytes)` entries.
pub fn write_tar_bytes(entries: &[(&str, &[u8])]) -> io::Result<Vec<u8>> {
    let mut b = tar::Builder::new(Vec::new());
    for (name, body) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, *name, *body)?;
    }
    b.into_inner()
}

/// Writes a single `.tar.gz` archive containing one file from disk (used in tests).
pub fn write_tar_gz_file(dest: &Path, inner_name: &str, src_file: &Path) -> io::Result<()> {
    let gz = flate2::write::GzEncoder::new(std::fs::File::create(dest)?, flate2::Compression::default());
    let mut b = tar::Builder::new(gz);
    b.append_path_with_name(src_file, inner_name)?;
    b.into_inner()?.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn tar_with_symlink(dest: &Path) {
        let mut b = tar::Builder::new(std::fs::File::create(dest).unwrap());
        for (name, body) in [("d/a.txt", &b"aaa"[..]), ("e/b.txt", b"bbb"), ("top.txt", b"t")] {
            let mut h = tar::Header::new_gnu();
            h.set_size(body.len() as u64);
            h.set_mode(0o644);
            b.append_data(&mut h, name, body).unwrap();
        }
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Directory);
        h.set_size(0);
        h.set_mode(0o755);
        b.append_data(&mut h, "d/", io::empty()).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        b.append_link(&mut h, "d/link", "a.txt").unwrap();
        b.into_inner().unwrap().flush().unwrap();
    }

    fn names(arc: &Path) -> Vec<String> {
        let mut ar = tar::Archive::new(std::fs::File::open(arc).unwrap());
        ar.entries().unwrap().map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn drop_extracted_keeps_links_and_their_folder() {
        let dir = std::env::temp_dir().join(format!("folderfox-tar-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (src, out) = (dir.join("a.tar"), dir.join("b.tar"));
        tar_with_symlink(&src);
        let under = |p: &str, n: &str| p == n || p.strip_prefix(n).is_some_and(|r| r.starts_with('/'));
        let edit = |p: &str| if under(p.trim_end_matches('/'), "d") || under(p, "e") { crate::Edit::DropExtracted } else { crate::Edit::Keep };
        rewrite_observed(&src, &out, &dir.join("p.tar"), Comp::Plain, 1, &edit, &crate::NoObserver).unwrap();
        // d/a.txt and e/ are gone; the link stays and so does its folder.
        assert_eq!(names(&out), ["top.txt", "d/", "d/link"]);
        // Plain Drop (a user delete) still removes everything.
        let edit = |p: &str| if under(p.trim_end_matches('/'), "d") { crate::Edit::Drop } else { crate::Edit::Keep };
        let out2 = rewrite_observed(&src, &out, &dir.join("p.tar"), Comp::Plain, 1, &edit, &crate::NoObserver).unwrap();
        assert!(!names(&out2).iter().any(|n| n.starts_with('d')));
        assert_eq!(out2, dir.join("b (2).tar"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
