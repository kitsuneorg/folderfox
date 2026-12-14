//! RAR 1.5–5 browsing and parallel extraction via `rarchive` (pure Rust, MIT).
//! Supports single-file, encrypted, and multi-volume sets (`.part1.rar`, `.rar` + `.r00`).

use std::fs::File;
use std::io::{self, BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use crate::{ArchiveItem, Observer, safe_rel};

fn map_err(e: rarchive::Error) -> String {
    match e {
        rarchive::Error::Io(x) => format!("Не удалось прочитать RAR: {x}"),
        rarchive::Error::NotArchive => "Файл не является архивом RAR или повреждён".into(),
        rarchive::Error::OldFormat => "Слишком старый формат RAR 1.3/1.4".into(),
        rarchive::Error::NeedPassword => "Архив защищён паролем".into(),
        rarchive::Error::BadPassword => "Неверный пароль архива".into(),
        rarchive::Error::BadChecksum(name) => format!("Контрольная сумма не совпадает: {name}"),
        rarchive::Error::Corrupt(w) => format!("Повреждённый RAR-архив: {w}"),
        rarchive::Error::Unsupported(w) => format!("Неподдерживаемая функция RAR: {w}"),
    }
}

pub fn list(path: &Path, password: Option<&str>) -> Result<Vec<ArchiveItem>, String> {
    let a = rarchive::Archive::open_with_password(path, password).map_err(map_err)?;
    Ok(a.entries()
        .iter()
        .filter(|e| !e.is_link)
        .map(|e| ArchiveItem {
            path: e.name.replace('\\', "/").trim_matches('/').to_string(),
            is_dir: e.is_dir,
            size: if e.is_dir { 0 } else { e.size },
            modified: e.mtime,
            encrypted: e.encrypted,
        })
        .collect())
}

struct ExtractState<'a> {
    dest: &'a Path,
    inner: &'a str,
    prefix: String,
    first_out: Mutex<Option<PathBuf>>,
    error: Mutex<Option<String>>,
    obs: &'a dyn Observer,
    written: std::sync::atomic::AtomicU64,
}

struct Sink<'a> {
    st: &'a ExtractState<'a>,
    open: Option<(BufWriter<File>, PathBuf, Option<SystemTime>)>,
}

impl rarchive::Sink for Sink<'_> {
    fn begin(&mut self, e: &rarchive::Entry) -> io::Result<bool> {
        if e.is_link {
            return Ok(false);
        }
        self.check_cancel()?;
        let clean = e.name.replace('\\', "/").trim_matches('/').to_string();
        let rel_str = if self.st.inner.is_empty() {
            clean
        } else if clean == self.st.inner {
            clean.rsplit('/').next().unwrap_or(&clean).to_string()
        } else if let Some(rest) = clean.strip_prefix(&self.st.prefix) {
            let root_name = self.st.inner.rsplit('/').next().unwrap_or(self.st.inner);
            format!("{root_name}/{rest}")
        } else {
            return Ok(false);
        };
        let Some(rel) = safe_rel(&rel_str) else {
            return Ok(false);
        };
        let target = self.st.dest.join(&rel);
        if e.is_dir {
            crate::create_dir_all_no_symlink(self.st.dest, &target)?;
            let mut first = self.st.first_out.lock().unwrap_or_else(|e| e.into_inner());
            if first.is_none() {
                *first = Some(target);
            }
            return Ok(false);
        }
        if let Some(parent) = target.parent() {
            crate::create_dir_all_no_symlink(self.st.dest, parent)?;
        }
        let (file, actual) = crate::create_new_unique(&target)?;
        self.st.obs.begin_file(&rel_str);
        {
            let mut first = self.st.first_out.lock().unwrap_or_else(|e| e.into_inner());
            if first.is_none() {
                *first = Some(if self.st.inner.is_empty() || rel.components().count() == 1 {
                    actual.clone()
                } else {
                    let root_name = self.st.inner.rsplit('/').next().unwrap_or(self.st.inner);
                    self.st.dest.join(root_name)
                });
            }
        }
        self.open = Some((BufWriter::with_capacity(256 * 1024, file), actual, e.mtime));
        Ok(true)
    }

    fn data(&mut self, b: &[u8]) -> io::Result<()> {
        const MAX_RAR_EXTRACT_BYTES: u64 = 50u64 * 1024 * 1024 * 1024;
        self.check_cancel()?;
        let prev = self.st.written.fetch_add(b.len() as u64, std::sync::atomic::Ordering::Relaxed);
        if prev.saturating_add(b.len() as u64) > MAX_RAR_EXTRACT_BYTES {
            return Err(io::Error::other("archive extraction byte limit exceeded"));
        }
        if let Some((w, _, _)) = &mut self.open {
            w.write_all(b)?;
            self.st.obs.bytes(b.len() as u64);
        }
        Ok(())
    }

    fn end(&mut self, _: &rarchive::Entry) -> io::Result<()> {
        if let Some((w, target, mtime)) = self.open.take() {
            let file = w.into_inner().map_err(|e| {
                let _ = std::fs::remove_file(&target);
                e.into_error()
            })?;
            if let Some(t) = mtime {
                let _ = file.set_modified(t);
            }
            self.st.obs.file_done();
        }
        Ok(())
    }
}

impl Sink<'_> {
    /// Fails (and remembers why) once the user cancelled; the half-written
    /// file is removed when the sink is dropped.
    fn check_cancel(&self) -> io::Result<()> {
        if self.st.obs.cancelled() {
            *self.st.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::CANCELLED.to_string());
            return Err(io::Error::other(crate::CANCELLED));
        }
        Ok(())
    }
}

impl Drop for Sink<'_> {
    fn drop(&mut self) {
        if let Some((w, target, _)) = self.open.take() {
            drop(w);
            let _ = std::fs::remove_file(&target);
        }
    }
}

/// Extracts `inner` (empty = whole archive, or single file / folder prefix) into `dest`.
pub fn extract(
    path: &Path,
    inner: &str,
    dest: &Path,
    password: Option<&str>,
    obs: &dyn Observer,
) -> Result<PathBuf, String> {
    let a = rarchive::Archive::open_with_password(path, password).map_err(map_err)?;
    if let Some((e, why)) = a.unsupported() {
        return Err(format!("{} (\"{}\")", map_err(why), e.name));
    }
    if a.needs_password() {
        if password.is_none() {
            return Err("Архив защищён паролем".into());
        }
        a.verify_password().map_err(map_err)?;
    }
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let inner = inner.trim_matches('/');
    let prefix = if inner.is_empty() {
        String::new()
    } else {
        format!("{inner}/")
    };
    let st = ExtractState {
        dest,
        inner,
        prefix,
        first_out: Mutex::new(None),
        error: Mutex::new(None),
        obs,
        written: std::sync::atomic::AtomicU64::new(0),
    };
    if let Err(e) = a.extract_parallel(rarchive::threads(), || Sink { st: &st, open: None }) {
        if let Some(err) = st.error.lock().unwrap_or_else(|e| e.into_inner()).take() {
            return Err(err);
        }
        return Err(map_err(e));
    }
    let out = st.first_out.into_inner().unwrap_or_else(|e| e.into_inner());
    out.ok_or_else(|| format!("Запись не найдена в RAR: {inner}"))
}

#[cfg(test)]
mod collision_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct CancelAfterBegin(AtomicBool);
    impl Observer for CancelAfterBegin {
        fn begin_file(&self, _: &str) {
            self.0.store(true, Ordering::Relaxed);
        }
        fn cancelled(&self) -> bool {
            self.0.load(Ordering::Relaxed)
        }
    }

    fn check(inner: &str, cancel: bool) {
        use std::time::UNIX_EPOCH;
        let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("ff-rar-{}-{unique}", std::process::id()));
        std::fs::create_dir(&d).unwrap();
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        let old = out.join("report.txt");
        let copy = out.join("report (2).txt");
        std::fs::write(&old, b"old").unwrap();
        // rarchive accepts ZIP. Exercise this module's extract and Sink,
        // including cancellation after creation, independently of the codec.
        let archive = d.join("fixture.zip");
        let mut writer = zip::ZipWriter::new(File::create(&archive).unwrap());
        writer.start_file("report.txt", zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(b"new").unwrap();
        drop(writer.finish().unwrap());
        let observer = CancelAfterBegin(AtomicBool::new(false));
        let obs: &dyn Observer = if cancel { &observer } else { &crate::NoObserver };
        let result = extract(&archive, inner, &out, None, obs);
        let kept = std::fs::read(&old).ok();
        let created = std::fs::read(&copy).ok();
        let count = std::fs::read_dir(&out).unwrap().count();
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(kept.as_deref(), Some(&b"old"[..]), "existing file must survive");
        if cancel {
            assert_eq!(result.unwrap_err(), crate::CANCELLED);
            assert_eq!(count, 1);
            assert!(created.is_none());
        } else {
            assert_eq!(created.as_deref(), Some(&b"new"[..]));
            assert_eq!(result.unwrap(), copy);
        }
    }

    #[test]
    fn cancel_preserves_existing_file() {
        check("", true);
    }

    #[test]
    fn whole_archive_returns_actual_file() {
        check("", false);
    }

    #[test]
    fn single_member_returns_actual_file() {
        check("report.txt", false);
    }
}
