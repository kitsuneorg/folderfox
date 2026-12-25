//! 7-Zip (`.7z`) listing, streaming extraction and creation backed by `sevenz-rust2`.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::volume::open_source;
use crate::{ArchiveError, ArchiveItem, Observer};

/// Windows FILETIME (100 ns ticks since 1601-01-01) → `SystemTime`.
fn filetime_to_system(ft: u64) -> Option<SystemTime> {
    const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
    let secs = ft / 10_000_000;
    let nanos = ((ft % 10_000_000) * 100) as u32;
    secs.checked_sub(EPOCH_DIFF_SECS)
        .map(|s| UNIX_EPOCH + Duration::new(s, nanos))
}

fn map_err(e: sevenz_rust2::Error) -> ArchiveError {
    match e {
        sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_) => {
            ArchiveError::PasswordRequired
        }
        sevenz_rust2::Error::Io(e, _) => ArchiveError::Io(e),
        other => ArchiveError::Other(other.to_string()),
    }
}

/// Lists all entries in a `.7z` archive.
pub fn list(arc: &Path) -> Result<Vec<ArchiveItem>, ArchiveError> {
    let mut src = open_source(arc).map_err(ArchiveError::Io)?;
    let a = sevenz_rust2::Archive::read(&mut src, &sevenz_rust2::Password::empty()).map_err(map_err)?;
    Ok(a.files
        .iter()
        .enumerate()
        .map(|(i, f)| ArchiveItem {
            path: f.name.clone(),
            is_dir: f.is_directory,
            size: f.size,
            compressed_size: None,
            modified: filetime_to_system(u64::from(f.last_modified_date)),
            encrypted: !f.is_directory && a.is_file_encrypted(i),
        })
        .collect())
}

/// Streams entries of a `.7z` archive through `on_entry(name, is_dir, reader)`.
/// Returning `Err` from `on_entry` aborts extraction and propagates it.
pub fn for_each_entry<F>(
    arc: &Path,
    password: Option<&str>,
    mut on_entry: F,
) -> Result<(), ArchiveError>
where
    F: FnMut(&str, bool, &mut dyn io::Read) -> Result<(), ArchiveError>,
{
    let pw = password
        .map(sevenz_rust2::Password::from)
        .unwrap_or_else(sevenz_rust2::Password::empty);
    let src = open_source(arc).map_err(ArchiveError::Io)?;
    let mut reader = sevenz_rust2::ArchiveReader::new(src, pw).map_err(map_err)?;
    let encrypted = is_encrypted(reader.archive());
    let (mut failure, mut garbled) = (None, false);
    let walked = reader.for_each_entries(|entry, data| {
        let mut data = Watched { inner: data, failed: false };
        let res = on_entry(&entry.name, entry.is_directory, &mut data);
        garbled |= data.failed;
        if let Err(e) = res {
            failure = Some(e);
            return Ok(false);
        }
        Ok(true)
    });
    match (walked, failure) {
        (Ok(_), None) => Ok(()),
        (_, Some(e)) if e.is_cancelled() => Err(e),
        // With a wrong password the data decrypts to noise, which shows as a
        // broken stream or checksum.
        (_, Some(_)) if encrypted && garbled => Err(ArchiveError::PasswordRequired),
        (Err(_), None) if encrypted => Err(ArchiveError::PasswordRequired),
        (_, Some(e)) => Err(e),
        (Err(e), None) => Err(map_err(e)),
    }
}

fn is_encrypted(a: &sevenz_rust2::Archive) -> bool {
    a.blocks
        .iter()
        .flat_map(|b| &b.coders)
        .any(|c| c.encoder_method_id() == sevenz_rust2::EncoderMethod::ID_AES256_SHA256)
}

/// Remembers that reading the data itself failed (and not writing it).
struct Watched<'a> {
    inner: &'a mut dyn io::Read,
    failed: bool,
}

impl io::Read for Watched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf).inspect_err(|e| self.failed |= e.kind() != io::ErrorKind::Interrupted)
    }
}

/// How a new `.7z` is written.
#[derive(Clone, Copy, Debug)]
pub struct Packing<'a> {
    /// 0 stores, 1-9 are the LZMA presets.
    pub level: u32,
    /// Dictionary in bytes; `None` takes the one of the level.
    pub dict: Option<u32>,
    /// AES-256 of the contents; file names stay readable, as in 7-Zip by default.
    pub password: Option<&'a str>,
}

/// The dictionary of the LZMA presets.
pub fn level_dict(level: u32) -> u32 {
    let mib = match level {
        0 | 1 => 1,
        2 => 2,
        3 | 4 => 4,
        5 | 6 => 8,
        7 => 16,
        8 => 32,
        _ => 64,
    };
    mib << 20
}

/// Memory one compressing thread needs: the match finder takes about 11.5
/// dictionaries, plus the piece of data it works on.
fn thread_memory(dict: u64) -> u64 {
    dict * 12 + chunk_of(dict)
}

fn chunk_of(dict: u64) -> u64 {
    (dict * 2).max(8 << 20)
}

/// More threads are not started when they would need more memory than this.
const MEMORY: u64 = 2 << 30;

fn threads_for(dict: u64) -> u32 {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
    (MEMORY / thread_memory(dict)).clamp(1, cores.min(16)) as u32
}

/// About how much memory packing with this dictionary takes.
pub fn pack_memory(dict: u32) -> u64 {
    thread_memory(u64::from(dict)) * u64::from(threads_for(u64::from(dict)))
}

/// A source file opened on the first read and closed at its end, so a block of
/// thousands of files does not hold as many handles.
struct LazyFile<'a> {
    path: &'a Path,
    name: &'a str,
    file: Option<std::fs::File>,
    done: bool,
    obs: &'a dyn Observer,
}

impl io::Read for LazyFile<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.obs.cancelled() {
            return Err(io::Error::other(crate::CANCELLED));
        }
        let failed = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", self.path.display()));
        if self.file.is_none() {
            self.obs.begin_file(self.name);
            self.file = Some(std::fs::File::open(self.path).map_err(failed)?);
        }
        let Some(file) = &mut self.file else { return Ok(0) };
        let n = loop {
            match file.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                r => break r.map_err(failed)?,
            }
        };
        if n == 0 {
            self.file = None;
            self.done = true;
            self.obs.file_done();
        } else {
            self.obs.bytes(n as u64);
        }
        Ok(n)
    }
}

fn entry_of(src: &Path, name: &str) -> sevenz_rust2::ArchiveEntry {
    #[allow(unused_mut)]
    let mut entry = sevenz_rust2::ArchiveEntry::from_path(src, name.trim_end_matches('/').to_string());
    #[cfg(unix)]
    if let Ok(meta) = std::fs::metadata(src) {
        use std::os::unix::fs::MetadataExt as _;
        // The Unix mode in the upper half, as p7zip and 7-Zip write it.
        entry.has_windows_attributes = true;
        entry.windows_attributes = 0x8000 | (meta.mode() << 16) | if meta.is_dir() { 0x10 } else { 0x20 };
    }
    entry
}

/// Writes the new archive `dest` from `plan` (file on disk, name inside; names
/// of folders end in '/'). Files are packed in solid blocks by type. Stops with
/// [`crate::CANCELLED`] when `obs` asks to. Returns the temp file actually
/// created (it may carry a suffix when `dest` was already taken); on failure
/// that temp file is removed.
pub fn create_observed(
    dest: &Path,
    plan: &[(PathBuf, String)],
    how: Packing<'_>,
    obs: &dyn Observer,
) -> Result<PathBuf, String> {
    use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
    use sevenz_rust2::{ArchiveWriter, EncoderConfiguration, EncoderMethod};

    let (file, actual) = crate::create_new_unique(dest).map_err(|e| e.to_string())?;
    let built = (move || -> Result<(), String> {
        let fail = |e: sevenz_rust2::Error| {
            if obs.cancelled() { crate::CANCELLED.to_string() } else { e.to_string() }
        };
        let mut files: Vec<(&Path, &str, u64)> = Vec::new();
        let mut w = ArchiveWriter::new(file).map_err(fail)?;
        // With the names encrypted too, the archive could not even be listed
        // without the password.
        w.set_encrypt_header(false);
        for (src, name) in plan {
            if obs.cancelled() {
                return Err(crate::CANCELLED.into());
            }
            let len = std::fs::metadata(src).map_err(|e| format!("{}: {e}", src.display()))?.len();
            if name.ends_with('/') || len == 0 {
                w.push_archive_entry::<io::Empty>(entry_of(src, name), None).map_err(fail)?;
                if !name.ends_with('/') {
                    obs.file_done();
                }
            } else {
                files.push((src, name, len));
            }
        }
        let total: u64 = files.iter().map(|f| f.2).sum();
        let wanted = how.dict.unwrap_or_else(|| level_dict(how.level));
        // A dictionary larger than the data only costs memory.
        let dict = u64::from(wanted).min(total.max(1 << 16).next_power_of_two()) as u32;

        let mut methods: Vec<EncoderConfiguration> = Vec::new();
        if let Some(pw) = how.password.filter(|p| !p.is_empty()) {
            let mut aes = AesEncoderOptions::new(sevenz_rust2::Password::from(pw));
            // 2^19 rounds, as 7-Zip does; the library's 2^8 is quick to guess.
            aes.num_cycles_power = 19;
            methods.push(aes.into());
        }
        if how.level == 0 {
            methods.push(EncoderConfiguration::new(EncoderMethod::COPY));
        } else {
            let mut lzma = match threads_for(u64::from(dict)) {
                1 => Lzma2Options::from_level(how.level),
                n => Lzma2Options::from_level_mt(how.level, n, chunk_of(u64::from(dict))),
            };
            lzma.set_dictionary_size(dict);
            methods.push(lzma.into());
        }
        w.set_content_methods(methods);

        // Files of one type next to each other compress better.
        let ext = |n: &str| n.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
        files.sort_by_cached_key(|(_, name, _)| (ext(name), name.to_string()));
        // One file is read by unpacking its block up to it: blocks stay small
        // enough to open a file from the archive quickly.
        let block = (u64::from(dict) * 4).max(64 << 20);
        let mut rest = files.as_slice();
        while !rest.is_empty() {
            let mut size = 0u64;
            let full = |f: &(&Path, &str, u64)| {
                size = size.saturating_add(f.2);
                size >= block
            };
            let n = rest.iter().position(full).map_or(rest.len(), |i| i + 1);
            let (now, later) = rest.split_at(n);
            rest = later;
            let entries = now.iter().map(|(src, name, _)| entry_of(src, name)).collect();
            let readers = now
                .iter()
                .map(|&(path, name, _)| LazyFile { path, name, file: None, done: false, obs }.into())
                .collect::<Vec<sevenz_rust2::SourceReader<_>>>();
            w.push_archive_entries(entries, readers).map_err(fail)?;
        }
        let file = w.finish().map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())
    })();
    match built {
        Ok(()) => Ok(actual),
        Err(e) => {
            let _ = std::fs::remove_file(&actual);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn listing_reports_encrypted_entries() {
        let dir = std::env::temp_dir().join(format!("folderfox-7z-enc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("plain.txt");
        std::fs::write(&plain, b"public contents").unwrap();
        let secret = dir.join("secret.txt");
        std::fs::write(&secret, b"private contents").unwrap();
        let plan_plain = vec![(plain.clone(), "plain.txt".to_string())];
        let plan_enc = vec![(secret.clone(), "secret.txt".to_string())];

        let open = dir.join("open.7z");
        create_observed(&open, &plan_plain, Packing { level: 1, dict: None, password: None }, &crate::NoObserver).unwrap();
        let items = list(&open).unwrap();
        assert_eq!(items.len(), 1);
        assert!(!items[0].encrypted);

        let locked = dir.join("locked.7z");
        create_observed(&locked, &plan_enc, Packing { level: 1, dict: None, password: Some("pw") }, &crate::NoObserver).unwrap();
        let items = list(&locked).unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].encrypted);
        for_each_entry(&locked, Some("pw"), |_, _, r| {
            let mut v = Vec::new();
            io::Read::read_to_end(r, &mut v)?;
            assert_eq!(v, b"private contents");
            Ok(())
        })
        .unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_and_corrupt_sevenz_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in [
            ("empty.7z", &b""[..]),
            ("garbage.7z", b"not a 7z archive"),
            ("signature.7z", b"7z\xbc\xaf\x27\x1c\x00\x04"),
        ] {
            let p = dir.path().join(name);
            std::fs::write(&p, body).unwrap();
            assert!(list(&p).is_err(), "{name}: list must fail");
            let mut called = false;
            let res = for_each_entry(&p, None, |_, _, _| {
                called = true;
                Ok(())
            });
            assert!(res.is_err(), "{name}: extraction must fail");
            assert!(!called, "{name}: no entry should be delivered");
        }
        let src = dir.path().join("f.txt");
        std::fs::write(&src, vec![b'x'; 4096]).unwrap();
        let good = dir.path().join("good.7z");
        create_observed(
            &good,
            &[(src, "f.txt".to_string())],
            Packing { level: 1, dict: None, password: None },
            &crate::NoObserver,
        )
        .unwrap();
        let bytes = std::fs::read(&good).unwrap();
        for (i, cut) in [bytes.len() / 2, bytes.len() - 1].into_iter().enumerate() {
            let p = dir.path().join(format!("cut{i}.7z"));
            std::fs::write(&p, &bytes[..cut]).unwrap();
            assert!(list(&p).is_err(), "cut {cut}: list must fail");
            assert!(for_each_entry(&p, None, |_, _, _| Ok(())).is_err(), "cut {cut}: extraction must fail");
        }
    }

    #[test]
    fn streaming_extraction_obeys_byte_limit() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big.bin");
        std::fs::write(&src, vec![b'a'; 200_000]).unwrap();
        let arc = dir.path().join("big.7z");
        create_observed(
            &arc,
            &[(src, "big.bin".to_string())],
            Packing { level: 0, dict: None, password: None },
            &crate::NoObserver,
        )
        .unwrap();
        let run = |limit: u64| -> Result<Vec<u8>, ArchiveError> {
            let used = std::sync::atomic::AtomicU64::new(0);
            let mut out = Vec::new();
            for_each_entry(&arc, None, |_, is_dir, r| {
                if !is_dir {
                    crate::copy_observed_limited(r, &mut out, &used, limit, "limit", &crate::NoObserver)?;
                }
                Ok(())
            })?;
            Ok(out)
        };
        assert_eq!(run(200_000).unwrap().len(), 200_000);
        let err = run(100_000).unwrap_err();
        assert!(matches!(err, ArchiveError::LimitExceeded(ref m) if m == "limit"), "{err}");
    }
}
