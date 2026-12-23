//! Programs other people make that FolderFox can use, downloaded from the
//! settings on request: ffmpeg, libmpv and fzf.
//!
//! The version, the address and the SHA-256 of every archive are written
//! here, in the signed program, so it does not matter who serves the file.
//! The projects keep the files of these releases; taking a newer one means
//! changing the entry and its sum. What the user installed comes first, these
//! are the last place looked at.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use crate::i18n::{tr, trf};
use crate::ops::Job;

pub struct Dep {
    pub id: &'static str,
    /// As people know it.
    pub name: &'static str,
    pub version: &'static str,
    pub url: &'static str,
    /// Of the archive.
    pub sha256: &'static str,
    pub size: u64,
    /// Files taken out of it, by their names.
    pub files: &'static [&'static str],
    /// Target architecture of the archive (`x86_64` or `aarch64`).
    pub arch: &'static str,
}

#[cfg(windows)]
pub const LIST: &[Dep] = &[
    Dep {
        id: "libmpv",
        name: "libmpv",
        version: "0.42.0",
        url: "https://github.com/mpv-player/mpv/releases/download/v0.42.0/libmpv-v0.42.0-x86_64-w64-mingw32-gpl.zip",
        sha256: "b99e0d183024ae479d1b36a93fa262c0297dfb025b99715b98da377ffb6c2913",
        size: 65_742_725,
        files: &["libmpv-2.dll"],
        arch: "x86_64",
    },
    Dep {
        id: "ffmpeg",
        name: "ffmpeg",
        version: "9.1",
        url: "https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-essentials_build.zip",
        sha256: "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd",
        size: 119_467_219,
        files: &["ffmpeg.exe", "ffprobe.exe"],
        arch: "x86_64",
    },
    Dep {
        id: "fzf",
        name: "fzf",
        version: "0.75.0",
        url: "https://github.com/junegunn/fzf/releases/download/v0.75.0/fzf-0.75.0-windows_amd64.zip",
        sha256: "e3fb809d48094bea7f9f4df03b2fea33ae6e28a6cd32fdad9970cd79e1103901",
        size: 2_546_105,
        files: &["fzf.exe"],
        arch: "x86_64",
    },
];

/// The rest comes from the packages of the distribution, see `packages`.
#[cfg(not(windows))]
pub const LIST: &[Dep] = &[Dep {
    id: "fzf",
    name: "fzf",
    version: "0.75.0",
    url: "https://github.com/junegunn/fzf/releases/download/v0.75.0/fzf-0.75.0-linux_amd64.tar.gz",
    sha256: "0d6640f83582d991cf429754baad64b07e3a4e439a6019670f4b91da1314141c",
    size: 2_294_235,
    files: &["fzf"],
    arch: "x86_64",
}];

fn normalized_arch(arch: &str) -> &'static str {
    match arch {
        "x86_64" | "x64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        _ => "other",
    }
}

/// True when `dep` was built for `arch`.
pub fn dep_supports_arch(dep: &Dep, arch: &str) -> bool {
    let target = normalized_arch(dep.arch);
    target != "other" && target == normalized_arch(arch)
}

fn dep_for_arch(id: &str, arch: &str) -> Option<&'static Dep> {
    LIST.iter().find(|d| d.id == id && dep_supports_arch(d, arch))
}

pub fn by_id(id: &str) -> Option<&'static Dep> {
    dep_for_arch(id, std::env::consts::ARCH)
}

/// Largest file taken out of an archive.
const MAX_FILE: u64 = 400 << 20;
/// A connection that says nothing for this long is made anew.
const STALL: Duration = Duration::from_secs(20);
const TRIES: u32 = 6;
const STAMP: &str = "tool.json";

/// Written after the files: what is there and its SHA-256.
#[derive(Debug, Serialize, Deserialize)]
struct Stamp {
    version: String,
    files: BTreeMap<String, String>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn root() -> Option<PathBuf> {
    crate::plugins::local_dir().map(|d| d.join("tools"))
}

fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn sum_of(path: &Path) -> std::io::Result<String> {
    digest_of(&mut std::fs::File::open(path)?)
}

fn digest_of(from: &mut impl Read) -> std::io::Result<String> {
    let (mut hash, mut buf) = (sha2::Sha256::new(), vec![0; 128 * 1024]);
    loop {
        match from.read(&mut buf) {
            Ok(0) => return Ok(hex(&hash.finalize())),
            Ok(n) => hash.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

fn stamp(dir: &Path) -> Option<Stamp> {
    serde_json::from_slice(&crate::util::read_limited(&dir.join(STAMP), 64 * 1024).ok()?).ok()
}

/// The downloaded version of a program. May read its files, see `path`.
pub fn installed(dep: &Dep) -> Option<String> {
    if !dep_supports_arch(dep, std::env::consts::ARCH) {
        return None;
    }
    let dir = root()?.join(dep.id);
    let stamp = stamp(&dir)?;
    // A damaged one is offered for download again.
    dep.files.iter().all(|f| path(f).is_some()).then_some(stamp.version)
}

static FOUND: Mutex<Option<HashMap<String, Option<PathBuf>>>> = Mutex::new(None);

/// A downloaded file by its name. The first question about a file reads all
/// of it to compare the sum, so ask off the UI thread first (`warm`).
pub fn path(file: &str) -> Option<PathBuf> {
    let mut found = lock(&FOUND);
    let found = found.get_or_insert_default();
    if let Some(known) = found.get(file) {
        return known.clone();
    }
    let path = LIST
        .iter()
        .find(|d| d.files.contains(&file) && dep_supports_arch(d, std::env::consts::ARCH))
        .and_then(|d| checked(&root()?.join(d.id), file));
    found.insert(file.to_string(), path.clone());
    path
}

fn checked(dir: &Path, file: &str) -> Option<PathBuf> {
    let (want, path) = (stamp(dir)?.files.remove(file)?, dir.join(file));
    if sum_of(&path).ok()? == want {
        return Some(path);
    }
    crate::report::note(format!("{file} is damaged and not used"));
    None
}

/// Checks the downloaded files ahead of their use.
pub fn warm() {
    for file in LIST.iter().flat_map(|d| d.files) {
        path(file);
    }
}

/// What other parts remember about programs being there.
fn forget() {
    *lock(&FOUND) = None;
    crate::convert::forget_ffmpeg();
    warm();
    crate::player::look_again();
}

/// Downloads a program as a job of the operations list. Blocks.
pub fn install(dep: &'static Dep, mirror: &str) -> Result<(), String> {
    if !dep_supports_arch(dep, std::env::consts::ARCH) {
        return Err(trf("{} не поддерживается на этой архитектуре", &[&dep.name]));
    }
    let root = root().ok_or("no folder for programs")?;
    let home = root.join(dep.id);
    let job = crate::ops::plugin_job(home.clone());
    *lock(&job.title) = format!("{} {}", dep.name, dep.version);
    job.total_bytes.store(dep.size, Ordering::Relaxed);
    let result = std::fs::create_dir_all(&root)
        .map_err(|e| e.to_string())
        .and_then(|_| install_into(&root, dep, &crate::updater::apply_mirror(mirror, dep.url), &job));
    crate::ops::finish_plugin_job(&job, result.as_ref().err().cloned());
    result?;
    crate::report::note(format!("{} {} downloaded", dep.id, dep.version));
    forget();
    Ok(())
}

fn install_into(root: &Path, dep: &Dep, url: &str, job: &Arc<Job>) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let (fresh, old) = (root.join(format!(".new-{}", dep.id)), root.join(format!(".old-{}", dep.id)));
    for dir in [&fresh, &old] {
        if dir.exists() {
            std::fs::remove_dir_all(dir).map_err(io)?;
        }
    }
    std::fs::create_dir_all(&fresh).map_err(io)?;
    let made = (|| {
        let archive = fresh.join("archive");
        let sum = download(url, &archive, dep.size, &Watch { cancel: &job.cancel, paused: &job.paused, done: &job.done_bytes })?;
        if sum != dep.sha256 {
            return Err(tr("Контрольная сумма не совпала, файл удалён").to_string());
        }
        let files = if dep.url.ends_with(".zip") {
            from_zip(&archive, &fresh, dep.files)?
        } else {
            from_tar_gz(&archive, &fresh, dep.files)?
        };
        std::fs::remove_file(&archive).map_err(io)?;
        let stamp = Stamp { version: dep.version.into(), files };
        std::fs::write(fresh.join(STAMP), serde_json::to_vec(&stamp).map_err(|e| e.to_string())?).map_err(io)?;
        let home = root.join(dep.id);
        if home.exists() {
            std::fs::rename(&home, &old).map_err(|e| trf("Программа занята, закройте FolderFox и повторите: {}", &[&e]))?;
        }
        std::fs::rename(&fresh, &home).map_err(|e| {
            let _ = std::fs::rename(&old, &home);
            e.to_string()
        })
    })();
    let _ = std::fs::remove_dir_all(&fresh);
    let _ = std::fs::remove_dir_all(&old);
    made
}

pub fn remove(dep: &Dep) -> Result<(), String> {
    let dir = root().ok_or("no folder for programs")?.join(dep.id);
    // Renamed first: a program in use stays whole then.
    let gone = dir.with_file_name(format!(".old-{}", dep.id));
    let _ = std::fs::remove_dir_all(&gone);
    std::fs::rename(&dir, &gone).map_err(|e| trf("Программа занята, закройте FolderFox и повторите: {}", &[&e]))?;
    let _ = std::fs::remove_dir_all(&gone);
    crate::report::note(format!("{} removed", dep.id));
    forget();
    Ok(())
}

fn agent() -> ureq::Agent {
    crate::util::ensure_tls_provider();
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .https_only(!cfg!(test))
        .build()
        .new_agent()
}

/// The switches of a download and how far it got.
pub struct Watch<'a> {
    pub cancel: &'a AtomicBool,
    pub paused: &'a AtomicBool,
    pub done: &'a AtomicU64,
}

/// Downloads to `to`, going on where a broken connection stopped, and
/// returns the SHA-256.
pub fn download(url: &str, to: &Path, size: u64, job: &Watch) -> Result<String, String> {
    let mut file =
        std::fs::OpenOptions::new().create(true).truncate(true).read(true).write(true).open(to).map_err(|e| e.to_string())?;
    let (agent, mut done, mut failed) = (agent(), 0, 0);
    while done < size {
        let before = done;
        match part(&agent, url, &mut file, &mut done, size, job) {
            Ok(()) if done == size => break,
            _ if job.cancel.load(Ordering::Relaxed) => return Err(tr("Отменено").into()),
            result => {
                failed = if done > before { 0 } else { failed + 1 };
                if failed == TRIES {
                    return Err(result.err().unwrap_or_else(|| tr("Файл загружен не полностью").into()));
                }
                std::thread::sleep(Duration::from_millis(300) * failed);
            }
        }
    }
    file.flush().and_then(|_| file.seek(SeekFrom::Start(0))).map_err(|e| e.to_string())?;
    digest_of(&mut file).map_err(|e| e.to_string())
}

/// One connection. The reading is done on a thread of its own: a silent
/// server would hold up the cancel button otherwise.
fn part(
    agent: &ureq::Agent,
    url: &str,
    file: &mut std::fs::File,
    done: &mut u64,
    size: u64,
    job: &Watch,
) -> Result<(), String> {
    let (tx, rx) = mpsc::sync_channel::<Result<(bool, Vec<u8>), String>>(8);
    let (agent, url, from) = (agent.clone(), url.to_string(), *done);
    std::thread::spawn(move || {
        let mut ask = agent.get(&url).header("User-Agent", concat!("FolderFox/", env!("CARGO_PKG_VERSION")));
        if from > 0 {
            ask = ask.header("Range", format!("bytes={from}-"));
        }
        let mut answer = match ask.call() {
            Ok(a) => a,
            Err(e) => return drop(tx.send(Err(e.to_string()))),
        };
        let goes_on = answer.status().as_u16() == 206;
        let mut body = answer.body_mut().as_reader();
        loop {
            let mut piece = vec![0; 128 * 1024];
            match body.read(&mut piece) {
                Ok(0) => return,
                Ok(n) => {
                    piece.truncate(n);
                    if tx.send(Ok((goes_on, piece))).is_err() {
                        return;
                    }
                }
                Err(e) => return drop(tx.send(Err(e.to_string()))),
            }
        }
    });
    let (mut heard, mut first) = (Instant::now(), true);
    loop {
        if job.cancel.load(Ordering::Relaxed) {
            return Err(tr("Отменено").into());
        }
        while job.paused.load(Ordering::Relaxed) && !job.cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
            heard = Instant::now();
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Ok((goes_on, piece))) => {
                heard = Instant::now();
                if std::mem::replace(&mut first, false) {
                    // The server may send all of it again.
                    *done = if goes_on { from } else { 0 };
                    file.set_len(*done).and_then(|_| file.seek(SeekFrom::Start(*done))).map_err(|e| e.to_string())?;
                }
                if *done + piece.len() as u64 > size {
                    *done = 0;
                    return Err(tr("Контрольная сумма не совпала, файл удалён").into());
                }
                file.write_all(&piece).map_err(|e| e.to_string())?;
                *done += piece.len() as u64;
                job.done.store(*done, Ordering::Relaxed);
            }
            Ok(Err(e)) => return Err(e),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) if heard.elapsed() > STALL + Duration::from_secs(if first { 25 } else { 0 }) => {
                return Err(tr("Сервер не отвечает").into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Writes one file of an archive; returns its SHA-256.
fn put(from: impl Read, to: &Path) -> Result<String, String> {
    let mut out = std::fs::File::create_new(to).map_err(|e| e.to_string())?;
    let (mut from, mut hash, mut buf, mut size) = (from.take(MAX_FILE + 1), sha2::Sha256::new(), vec![0; 128 * 1024], 0);
    loop {
        let n = from.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > MAX_FILE {
            return Err("a file of the archive is too large".into());
        }
        hash.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        out.set_permissions(std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    Ok(hex(&hash.finalize()))
}

fn all_there(files: BTreeMap<String, String>, want: &[&str]) -> Result<BTreeMap<String, String>, String> {
    match want.iter().find(|w| !files.contains_key(**w)) {
        Some(w) => Err(format!("{w} is not in the archive")),
        None => Ok(files),
    }
}

fn from_zip(archive: &Path, to: &Path, want: &[&str]) -> Result<BTreeMap<String, String>, String> {
    let file = std::io::BufReader::new(std::fs::File::open(archive).map_err(|e| e.to_string())?);
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut out = BTreeMap::new();
    for i in 0..zip.len() {
        let f = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = f.name().map_err(|e| e.to_string())?.rsplit('/').next().unwrap_or("").to_string();
        if f.is_file() && want.contains(&name.as_str()) {
            let sum = put(f, &to.join(&name))?;
            out.insert(name, sum);
        }
    }
    all_there(out, want)
}

fn from_tar_gz(archive: &Path, to: &Path, want: &[&str]) -> Result<BTreeMap<String, String>, String> {
    let file = std::io::BufReader::new(std::fs::File::open(archive).map_err(|e| e.to_string())?);
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let mut out = BTreeMap::new();
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if entry.header().entry_type() == tar::EntryType::Regular && want.contains(&name) {
            let sum = put(entry, &to.join(name))?;
            out.insert(name.to_string(), sum);
        }
    }
    all_there(out, want)
}

// ---- Packages of the distribution ----

/// The command that installs the packages behind the missing `tools` (names
/// of `about::detect`), for the package manager found here.
pub fn packages(tools: &[&str]) -> Option<String> {
    let managers = [
        ("apt-get", "sudo apt install"),
        ("dnf", "sudo dnf install"),
        ("pacman", "sudo pacman -S"),
        ("zypper", "sudo zypper install"),
    ];
    let which = managers.iter().position(|(bin, _)| crate::util::find_executable(bin).is_some())?;
    package_command(managers[which].1, which, tools)
}

fn package_command(command: &str, manager: usize, tools: &[&str]) -> Option<String> {
    let mut names: Vec<&str> = Vec::new();
    for tool in tools {
        // apt, dnf, pacman, zypper.
        let by_manager = match *tool {
            "libmpv" => ["libmpv2", "mpv-libs", "mpv", "libmpv2"],
            "ffmpeg" | "ffprobe" => ["ffmpeg", "ffmpeg-free", "ffmpeg", "ffmpeg"],
            "git" => ["git"; 4],
            "fzf" => ["fzf"; 4],
            "gio (GVfs)" => ["gvfs-backends", "gvfs-smb", "gvfs-smb", "gvfs-backends"],
            "udisksctl (udisks2)" => ["udisks2"; 4],
            "wl-clipboard / xclip" => ["wl-clipboard"; 4],
            "sshfs" => ["sshfs", "fuse-sshfs", "sshfs", "sshfs"],
            "plocate / locate" => ["plocate"; 4],
            "xdg-utils" => ["xdg-utils"; 4],
            _ => continue,
        };
        if !names.contains(&by_manager[manager]) {
            names.push(by_manager[manager]);
        }
    }
    (!names.is_empty()).then(|| format!("{command} {}", names.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use std::io::{BufRead as _, BufReader};

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-deps-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    /// Serves `data`, breaking off every answer after `most` bytes.
    fn serve(data: Vec<u8>, most: usize) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x.zip", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut from = None;
                for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                    let line = line.unwrap_or_default().to_lowercase();
                    if let Some(r) = line.strip_prefix("range: bytes=") {
                        from = r.trim_end_matches('-').parse::<usize>().ok();
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                let rest = &data[from.unwrap_or(0).min(data.len())..];
                let status = if from.is_some() { "206 Partial Content" } else { "200 OK" };
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", rest.len());
                let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(&rest[..rest.len().min(most)]));
            }
        });
        url
    }

    fn dep(data: &[u8], files: &'static [&'static str]) -> Dep {
        let sha256: &'static str = hex(&sha2::Sha256::digest(data)).leak();
        Dep { id: "demo", name: "demo", version: "1", url: "x.zip", sha256, size: data.len() as u64, files, arch: "x86_64" }
    }

    fn with_job<T>(f: impl FnOnce(&Arc<Job>) -> T) -> T {
        let job = crate::ops::plugin_job(PathBuf::new());
        let out = f(&job);
        lock(&crate::ops::JOBS).retain(|j| j.id != job.id);
        out
    }

    #[test]
    fn goes_on_after_a_break_and_takes_the_files() {
        let root = temp("break");
        let body: Vec<u8> = (0..300_000u32).flat_map(|n| n.wrapping_mul(2_654_435_761).to_le_bytes()).collect();
        let data = zip_of(&[("a/bin/tool.exe", &body), ("a/other.exe", b"x"), ("a/README", b"r")]);
        let url = serve(data.clone(), 400_000);
        let dep = dep(&data, &["tool.exe"]);
        with_job(|job| install_into(&root, &dep, &url, job)).unwrap();
        let home = root.join("demo");
        assert_eq!(std::fs::read(home.join("tool.exe")).unwrap(), body);
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 2);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        assert_eq!(checked(&home, "tool.exe"), Some(home.join("tool.exe")));
        // Changed afterwards: not used.
        std::fs::write(home.join("tool.exe"), b"evil").unwrap();
        assert_eq!(checked(&home, "tool.exe"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn another_file_is_refused_and_the_old_one_stays() {
        let root = temp("refuse");
        std::fs::create_dir_all(root.join("demo")).unwrap();
        std::fs::write(root.join("demo").join("tool.exe"), b"old").unwrap();
        let good = zip_of(&[("tool.exe", b"good")]);
        let evil = zip_of(&[("tool.exe", b"evil")]);
        assert_eq!(good.len(), evil.len());
        let longer = [&good[..], b"more"].concat();
        for served in [evil, longer] {
            let url = serve(served, usize::MAX);
            assert!(with_job(|job| install_into(&root, &dep(&good, &["tool.exe"]), &url, job)).is_err());
            assert_eq!(std::fs::read(root.join("demo").join("tool.exe")).unwrap(), b"old");
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        }
        // The right archive without the file that was promised.
        let url = serve(good.clone(), usize::MAX);
        assert!(with_job(|job| install_into(&root, &dep(&good, &["tool.exe", "two.exe"]), &url, job)).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancel_is_heard_while_the_server_is_silent() {
        let root = temp("cancel");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x.zip", listener.local_addr().unwrap());
        let started = Instant::now();
        let result = with_job(|job| {
            job.cancel.store(true, Ordering::Relaxed);
            install_into(&root, &dep(b"x", &["tool.exe"]), &url, job)
        });
        assert!(result.is_err() && started.elapsed() < Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "downloads the real archives"]
    fn fetches_the_real_archives() {
        let root = temp("real");
        for d in LIST {
            with_job(|job| install_into(&root, d, d.url, job)).unwrap();
            for file in d.files {
                assert!(checked(&root.join(d.id), file).is_some(), "{file}");
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn downloads_match_the_running_architecture() {
        assert!(dep_for_arch("fzf", "x86_64").is_some());
        assert!(dep_for_arch("fzf", "aarch64").is_none());
        let x64 = dep(b"x", &["tool.exe"]);
        assert!(dep_supports_arch(&x64, "x86_64"));
        assert!(!dep_supports_arch(&x64, "aarch64"));
        let arm = Dep { id: "demo", name: "demo", version: "1", url: "x.zip", sha256: "", size: 0, files: &["tool"], arch: "aarch64" };
        assert!(dep_supports_arch(&arm, "aarch64"));
        assert!(!dep_supports_arch(&arm, "x86_64"));
        // Aliases map to the same target.
        assert!(dep_supports_arch(&x64, "amd64"));
        assert!(dep_supports_arch(&arm, "arm64"));
        // Unsupported architectures never get an x64 download.
        assert!(!dep_supports_arch(&x64, "riscv64"));
    }

    #[test]
    fn the_list_is_complete() {
        for d in LIST {
            assert!(d.url.starts_with("https://github.com/") && d.url.contains(d.version), "{}", d.id);
            assert!(d.sha256.len() == 64 && d.size > 0 && !d.files.is_empty(), "{}", d.id);
            assert!(matches!(d.arch, "x86_64" | "aarch64"), "{}", d.id);
        }
    }

    #[test]
    fn names_the_packages() {
        let of = |m, tools: &[&str]| package_command("install", m, tools);
        assert_eq!(of(0, &["libmpv", "ffmpeg", "ffprobe"]).as_deref(), Some("install libmpv2 ffmpeg"));
        assert_eq!(of(1, &["sshfs"]).as_deref(), Some("install fuse-sshfs"));
        assert_eq!(of(2, &["unknown"]), None);
    }
}
