//! Torrents, magnet links and FTP through one aria2 process, driven over
//! its JSON-RPC on this computer.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};

use crate::common::*;
use crate::tools;

pub struct Aria {
    child: Child,
    link: Link,
}

#[derive(Clone)]
struct Link {
    url: String,
    secret: String,
    client: ureq::Agent,
}

static ARIA: Mutex<Option<Aria>> = Mutex::new(None);
/// Last state of the paused ones, to clean up when they are cancelled.
static PAUSED: Mutex<Vec<(String, PathBuf, Value, HashSet<OsString>)>> = Mutex::new(Vec::new());

/// Removes what a paused download has written.
pub fn forget(what: &str) {
    lock(&PAUSED).retain(|(w, dir, status, before)| {
        if w == what {
            clean(status, dir, before);
        }
        w != what
    });
}

/// 32 random hexadecimal digits.
pub fn random() -> String {
    #[cfg(unix)]
    {
        use std::io::Read as _;
        let mut bytes = [0u8; 16];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom")
            && f.read_exact(&mut bytes).is_ok()
        {
            let mut out = String::with_capacity(32);
            for b in bytes {
                use std::fmt::Write as _;
                let _ = write!(out, "{b:02x}");
            }
            return out;
        }
    }
    use sha2::Digest as _;
    use std::hash::{BuildHasher as _, Hasher as _};
    let mut h = sha2::Sha256::new();
    for _ in 0..4 {
        h.update(std::collections::hash_map::RandomState::new().build_hasher().finish().to_le_bytes());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    h.update(now.to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    let digest = h.finalize();
    let mut out = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

impl Link {
    fn call(&self, method: &str, mut params: Vec<Value>) -> Result<Value, String> {
        params.insert(0, json!(format!("token:{}", self.secret)));
        let body = json!({ "jsonrpc": "2.0", "id": "1", "method": format!("aria2.{method}"), "params": params });
        let mut resp = self.client.post(&self.url).send_json(&body).map_err(|e| e.to_string())?;
        let answer: Value = resp.body_mut().read_json().map_err(|e| e.to_string())?;
        if let Some(e) = answer["error"]["message"].as_str() {
            return Err(e.to_string());
        }
        Ok(answer["result"].clone())
    }
}

/// Starts aria2 unless it runs.
fn link(program: &Path, data: &Path, proxy: &str) -> Result<Link, Stop> {
    let mut slot = lock(&ARIA);
    if let Some(a) = slot.as_mut()
        && matches!(a.child.try_wait(), Ok(None))
    {
        return Ok(a.link.clone());
    }
    // A port that is free right now.
    let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let secret = random();
    let conf = data.join("aria2.conf");
    let mut text = format!(
        "enable-rpc=true\nrpc-listen-all=false\nrpc-listen-port={port}\nrpc-secret={secret}\n\
         stop-with-process={}\nauto-file-renaming=true\nallow-overwrite=false\nseed-time=0\n\
         bt-save-metadata=false\nrpc-save-upload-metadata=false\nfollow-torrent=false\nmax-concurrent-downloads=50\nfile-allocation=none\n\
         bt-prioritize-piece=head=32M,tail=8M\n\
         max-connection-per-server=8\nsplit=8\nenable-dht=true\nbt-enable-lpd=false\nquiet=true\n",
        std::process::id()
    );
    if proxy.starts_with("http://") && !proxy.chars().any(char::is_control) {
        text += &format!("all-proxy={proxy}\n");
    }
    // In a file: a command line can be read by every user of the computer.
    write_private(&conf, text.as_bytes())?;
    let mut cmd = tools::command(program);
    cmd.arg(format!("--conf-path={}", conf.display())).current_dir(data);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = cmd.spawn()?;
    crate::common::ensure_tls_provider();
    let client = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .new_agent();
    let link = Link { url: format!("http://127.0.0.1:{port}/jsonrpc"), secret, client };
    let until = Instant::now() + Duration::from_secs(10);
    let ready = loop {
        if link.call("getVersion", Vec::new()).is_ok() {
            break true;
        }
        if Instant::now() > until || !matches!(child.try_wait(), Ok(None)) {
            break false;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let _ = std::fs::remove_file(&conf);
    if !ready {
        tools::end(&mut child);
        return failed(t("aria2 did not start", "aria2 не запустился"));
    }
    *slot = Some(Aria { child, link: link.clone() });
    Ok(link)
}

/// Ends aria2; unfinished files keep its ".aria2" state next to them.
pub fn quit() {
    if let Some(mut a) = lock(&ARIA).take() {
        let _ = a.link.call("shutdown", Vec::new());
        for _ in 0..30 {
            if !matches!(a.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        tools::end(&mut a.child);
    }
}

pub struct Task<'a> {
    /// A magnet or FTP link, or the path of a torrent file.
    pub what: &'a str,
    pub dir: &'a Path,
    pub rate: u64,
    /// Share until as much is sent as was received.
    pub seed: bool,
    /// The files were complete before: they are checked, not downloaded.
    pub complete: bool,
    pub proxy: &'a str,
}

fn num(v: &Value, key: &str) -> u64 {
    v[key].as_str().and_then(|s| s.parse().ok()).unwrap_or(0)
}

pub fn run(program: &Path, data: &Path, task: &Task, ctl: &Ctl, report: Report) -> Result<(), Stop> {
    std::fs::create_dir_all(task.dir)?;
    if task.what.starts_with("ftp") && !task.proxy.is_empty() && !task.proxy.starts_with("http://") {
        return failed(t("FTP works only through an http:// proxy", "FTP работает только через прокси http://"));
    }
    let before = not_ours(task.dir);
    lock(&PAUSED).retain(|(w, ..)| w != task.what);
    let link = link(program, data, task.proxy)?;
    let mut options = json!({ "dir": task.dir.to_string_lossy(), "max-download-limit": task.rate.to_string() });
    if task.seed {
        options["seed-ratio"] = json!("1.0");
        options["seed-time"] = json!("10080");
    }
    if task.complete {
        options["check-integrity"] = json!("true");
    }
    let file = PathBuf::from(task.what);
    let added = if file.is_absolute() {
        let bytes = std::fs::read(&file)?;
        if bytes.len() > 50 << 20 {
            return failed(t("this is not a torrent file", "это не торрент-файл"));
        }
        let torrent = base64::engine::general_purpose::STANDARD.encode(bytes);
        link.call("addTorrent", vec![json!(torrent), json!([]), options])
    } else {
        link.call("addUri", vec![json!([task.what]), options])
    };
    let mut gid = added.map_err(Stop::Failed)?.as_str().unwrap_or("").to_string();
    let (mut lost, mut sharing) = (0, false);
    loop {
        if let Err(stop) = ctl.sleep(Duration::from_millis(700)) {
            let s = link.call("tellStatus", vec![json!(gid)]).unwrap_or_default();
            let _ = link.call("forceRemove", vec![json!(gid)]);
            if stop == Stop::Cancelled && sharing {
                return Ok(());
            }
            if stop == Stop::Cancelled {
                std::thread::sleep(Duration::from_millis(300));
                clean(&s, task.dir, &before);
            } else {
                lock(&PAUSED).push((task.what.to_string(), task.dir.to_path_buf(), s, before));
            }
            return Err(stop);
        }
        let s = match link.call("tellStatus", vec![json!(gid)]) {
            Ok(s) => s,
            Err(e) => {
                lost += 1;
                if lost > 5 {
                    return failed(e);
                }
                continue;
            }
        };
        lost = 0;
        // A magnet link first loads the torrent itself, then that starts.
        if let Some(next) = s["followedBy"][0].as_str() {
            gid = next.to_string();
            continue;
        }
        let (done, total) = (num(&s, "completedLength"), num(&s, "totalLength"));
        let name = s["bittorrent"]["info"]["name"].as_str().unwrap_or("");
        let title = match name {
            "" if task.what.starts_with("ftp") => unpercent(task.what.rsplit('/').next().unwrap_or("")),
            name => name.to_string(),
        };
        let full = total > 0 && done == total;
        let meta = task.what.starts_with("magnet:") && s["bittorrent"]["info"].is_null();
        match s["status"].as_str().unwrap_or("") {
            "complete" if !meta => {
                mark(&s, task.dir);
                return Ok(());
            }
            "error" => {
                let text = s["errorMessage"].as_str().filter(|t| !t.is_empty()).unwrap_or("aria2");
                return failed(text.chars().take(250).collect::<String>());
            }
            "removed" => return Err(Stop::Cancelled),
            _ => {}
        }
        if full && !meta && !sharing {
            mark(&s, task.dir);
        }
        sharing = full && !meta;
        // aria2 goes on to share some torrents although told not to.
        if sharing && !task.seed {
            let _ = link.call("remove", vec![json!(gid)]);
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until
                && link.call("tellStatus", vec![json!(gid)]).is_ok_and(|s| s["status"] != "removed")
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            // Its state file stays behind after a removal.
            if !name.is_empty() && !name.contains(['/', '\\']) {
                let _ = std::fs::remove_file(task.dir.join(format!("{name}.aria2")));
            }
            return Ok(());
        }
        let note = if sharing {
            format!("{} · {}/{}", t("sharing", "раздаю"), size(num(&s, "uploadSpeed")), t("s", "с"))
        } else if meta {
            t("looking for the torrent", "ищу торрент").to_string()
        } else {
            let peers = num(&s, "connections");
            let speed = speed_note(num(&s, "downloadSpeed") as f64, total - done);
            [speed, format!("{}: {peers}", t("peers", "пиров"))].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(" · ")
        };
        let (done, total) = if meta { (0, 0) } else { (done, total) };
        let rate = num(&s, "downloadSpeed");
        let file = if meta { None } else { stream_video(&s, task.dir) };
        let streamable = file.is_some();
        report(Progress { title, done, total, note, sharing, rate, file, streamable, ..Default::default() });
    }
}

fn inside(dir: &Path, p: &Path) -> bool {
    p.strip_prefix(dir).is_ok_and(|r| {
        let parts: Vec<_> = r.components().collect();
        !parts.is_empty() && parts.iter().all(|c| matches!(c, std::path::Component::Normal(_)))
    })
}

/// Rejects symlinks and Windows directory junctions without mistaking OneDrive
/// cloud placeholders (`FILE_ATTRIBUTE_REPARSE_POINT` with a cloud reparse tag)
/// for links: Rust's `FileType::is_symlink()` on Windows already covers both
/// symbolic links and mount-point junctions.
fn is_link_or_reparse(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// A regular file strictly inside `dir`, with no symlink/reparse point in its
/// path and its canonical path confined to the canonical path of `dir`.
fn inside_real(dir: &Path, p: &Path) -> Option<PathBuf> {
    if !inside(dir, p) {
        return None;
    }
    let meta = std::fs::symlink_metadata(p).ok()?;
    if is_link_or_reparse(&meta) || !meta.is_file() {
        return None;
    }
    let mut cur = p.parent()?;
    while cur != dir {
        if !cur.starts_with(dir) {
            return None;
        }
        let meta = std::fs::symlink_metadata(cur).ok()?;
        if is_link_or_reparse(&meta) || !meta.is_dir() {
            return None;
        }
        cur = cur.parent()?;
    }
    let canon_dir = std::fs::canonicalize(dir).ok()?;
    let canon_p = std::fs::canonicalize(p).ok()?;
    if !canon_p.starts_with(&canon_dir) || canon_p == canon_dir {
        return None;
    }
    Some(p.to_path_buf())
}

/// Video containers that can be played while the rest of the torrent is still
/// downloading (paired with `bt-prioritize-piece=head=...,tail=...`).
fn is_video_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "ts"))
}

/// Minimum bytes of the video file itself already on disk before it may be played.
const STREAM_MIN_BYTES: u64 = 4 * 1024 * 1024;

/// The largest video file of an active torrent whose own bytes are already on disk.
#[allow(dead_code)]
fn stream_video(status: &Value, dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(u64, PathBuf)> = None;
    for f in status["files"].as_array()? {
        let path = PathBuf::from(f["path"].as_str().unwrap_or(""));
        if num(f, "completedLength") < STREAM_MIN_BYTES || !is_video_file(&path) {
            continue;
        }
        let Some(path) = inside_real(dir, &path) else {
            continue;
        };
        let length = num(f, "length");
        if best.as_ref().is_none_or(|(l, _)| length > *l) {
            best = Some((length, path));
        }
    }
    best.map(|(_, p)| p)
}

/// Windows asks before it starts a program from the internet.
fn mark(status: &Value, dir: &Path) {
    if cfg!(windows) {
        for f in status["files"].as_array().into_iter().flatten() {
            let path = PathBuf::from(f["path"].as_str().unwrap_or(""));
            if let Some(path) = inside_real(dir, &path) {
                crate::http::mark_as_downloaded(&path);
            }
        }
    }
}

/// What lies in `dir` before a job starts, without its own unfinished files
/// (those have a ".aria2" file): a cancel never touches it.
fn not_ours(dir: &Path) -> HashSet<OsString> {
    let names: HashSet<OsString> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name()).collect();
    let unfinished = |n: &OsString| {
        let mut state = n.clone();
        state.push(".aria2");
        names.contains(&state)
    };
    names.iter().filter(|n| !unfinished(n)).cloned().collect()
}

/// Removes what a cancelled job has written: only its own files in `dir`.
fn clean(status: &Value, dir: &Path, before: &HashSet<OsString>) {
    let files = status["files"].as_array().cloned().unwrap_or_default();
    let state = |p: &Path| PathBuf::from(format!("{}.aria2", p.display()));
    for f in &files {
        let path = PathBuf::from(f["path"].as_str().unwrap_or(""));
        let Some(path) = inside_real(dir, &path) else {
            continue;
        };
        // The ".aria2" file proves that the download is not a finished one.
        let top = path.strip_prefix(dir).ok().and_then(|r| r.components().next()).map(|c| dir.join(c));
        let top = top.filter(|t| t.file_name().is_some_and(|n| !before.contains(n)));
        let Some(top) = top.filter(|t| state(t).is_file() || state(&path).is_file() || t == &path && num(f, "completedLength") < num(f, "length"))
        else {
            continue;
        };
        let _ = std::fs::remove_file(&path);
        // Folders left empty on the way up.
        let mut up = path.parent();
        while let Some(d) = up.filter(|d| *d != dir && inside(dir, d)) {
            if std::fs::remove_dir(d).is_err() {
                break;
            }
            up = d.parent();
        }
        if !top.exists() {
            let _ = std::fs::remove_file(state(&top));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancel_removes_only_its_own_files() {
        let dir = std::env::temp_dir().join(format!("folderfox-torrent-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("show/one")).unwrap();
        for f in ["show/one/a.mkv", "show/mine.txt", "show.aria2", "other.mkv"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let path = |f: &str| dir.join(f).to_string_lossy().into_owned();
        let status = json!({ "files": [
            { "path": path("show/one/a.mkv"), "length": "9", "completedLength": "1" },
            { "path": path("other.mkv"), "length": "9", "completedLength": "9" },
            { "path": "/etc/hosts", "length": "9", "completedLength": "1" },
            { "path": path("../x"), "length": "9", "completedLength": "1" },
        ]});
        // Files that were there before the job stay, whatever aria2 says.
        clean(&status, &dir, &["show".into()].into());
        assert!(dir.join("show/one/a.mkv").exists());
        assert!(!not_ours(&dir).contains(std::ffi::OsStr::new("show")));
        assert!(not_ours(&dir).contains(std::ffi::OsStr::new("other.mkv")));
        clean(&status, &dir, &not_ours(&dir));
        assert!(!dir.join("show/one").exists());
        assert!(dir.join("show/mine.txt").exists() && dir.join("other.mkv").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stream_video_picks_largest_downloaded_video() {
        let dir = std::env::temp_dir().join(format!("folderfox-torrent-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("show")).unwrap();
        let small = dir.join("show/a.mp4");
        let big = dir.join("show/b.mkv");
        let _pending = dir.join("show/c.webm");
        std::fs::write(&small, b"x").unwrap();
        std::fs::write(&big, b"xx").unwrap();
        let path = |f: &str| dir.join(f).to_string_lossy().into_owned();
        let threshold = STREAM_MIN_BYTES.to_string();
        let status = json!({ "files": [
            { "path": path("show/a.mp4"), "length": "10485760", "completedLength": threshold },
            { "path": path("show/b.mkv"), "length": "20971520", "completedLength": "5242880" },
            { "path": path("show/c.webm"), "length": "31457280", "completedLength": "1048575" },
            { "path": path("show/d.txt"), "length": "41943040", "completedLength": "41943040" },
        ]});
        assert_eq!(stream_video(&status, &dir), Some(big));
        assert_eq!(stream_video(&status, &dir.join("elsewhere")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_video_rejects_symlink_escaping_dir() {
        let root = std::env::temp_dir().join(format!("folderfox-torrent-symlink-{}", std::process::id()));
        let dir = root.join("dir");
        let outside = root.join("outside");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let secret = outside.join("secret.mp4");
        std::fs::write(&secret, b"x").unwrap();
        let link = dir.join("evil.mp4");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&secret, &link).is_ok();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&secret, &link).is_ok();
        #[cfg(not(any(unix, windows)))]
        let made = false;
        if made {
            let dir_link = dir.join("show");
            #[cfg(unix)]
            let linked_dir = std::os::unix::fs::symlink(&outside, &dir_link).is_ok();
            #[cfg(windows)]
            let linked_dir = std::os::windows::fs::symlink_dir(&outside, &dir_link).is_ok();
            let mut files = vec![json!({
                "path": link.to_string_lossy().into_owned(),
                "length": "20971520",
                "completedLength": "8388608",
            })];
            if linked_dir {
                files.push(json!({
                    "path": dir_link.join("secret.mp4").to_string_lossy().into_owned(),
                    "length": "20971520",
                    "completedLength": "8388608",
                }));
            }
            let status = json!({ "files": files });
            assert_eq!(stream_video(&status, &dir), None);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn secrets_differ() {
        assert_eq!(random().len(), 32);
        assert_ne!(random(), random());
    }
}
