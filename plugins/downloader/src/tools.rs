//! Programs the downloader fetches when it first needs them: yt-dlp,
//! gallery-dl, Deno (yt-dlp runs YouTube's scripts in it) and aria2.
//! Everything comes from the projects' own releases and is checked against
//! the SHA-256 published there, aria2 against a fixed one.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use crate::common::*;
use crate::http;

const MAX: u64 = 200 << 20;
/// Sites change often, so these two are kept fresh.
const CHECK_EVERY: Duration = Duration::from_secs(2 * 24 * 3600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    YtDlp,
    GalleryDl,
    Deno,
    Aria2,
}

#[derive(Default, Serialize, Deserialize)]
struct Stamp {
    version: String,
    /// SHA-256 of the program itself: one changed on disk is fetched again.
    #[serde(default)]
    sha256: String,
    checked: u64,
}

/// What to download: link, SHA-256 and the file inside when it is a zip.
struct Source {
    version: String,
    url: String,
    sha256: String,
    inside: Option<&'static str>,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Tool::YtDlp => "yt-dlp",
            Tool::GalleryDl => "gallery-dl",
            Tool::Deno => "deno",
            Tool::Aria2 => "aria2c",
        }
    }

    fn file(self) -> String {
        format!("{}{}", self.name(), std::env::consts::EXE_SUFFIX)
    }

    fn find_source(self, client: &ureq::Agent, ctl: &Ctl) -> Result<Source, Stop> {
        let windows = cfg!(windows);
        match self {
            Tool::YtDlp => github(client, ctl, "yt-dlp/yt-dlp", if windows { "yt-dlp.exe" } else { "yt-dlp_linux" }, None),
            Tool::Deno if windows => {
                github(client, ctl, "denoland/deno", "deno-x86_64-pc-windows-msvc.zip", Some("deno.exe"))
            }
            Tool::Deno => github(client, ctl, "denoland/deno", "deno-x86_64-unknown-linux-gnu.zip", Some("deno")),
            Tool::GalleryDl => {
                let repo = "https://codeberg.org/api/v1/repos/mikf/gallery-dl/releases/latest";
                let release = json(client, ctl, repo)?;
                let version = release["tag_name"].as_str().unwrap_or("").to_string();
                if version.is_empty() || !version.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) {
                    return failed("gallery-dl: bad version");
                }
                let file = if windows { "gallery-dl.exe" } else { "gallery-dl.bin" };
                let base = format!("https://codeberg.org/mikf/gallery-dl/releases/download/{version}");
                let sums = http::fetch(client, &format!("{base}/SHA256SUMS"), 64 * 1024, ctl, &|_| {})?;
                let sha256 = sum_of(&String::from_utf8_lossy(&sums), file).ok_or(Stop::Failed("no checksum".into()))?;
                Ok(Source { version, url: format!("{base}/{file}"), sha256, inside: None })
            }
            Tool::Aria2 => Ok(Source {
                version: "1.37.0".into(),
                url: "https://github.com/aria2/aria2/releases/download/release-1.37.0/aria2-1.37.0-win-64bit-build1.zip".into(),
                sha256: "67d015301eef0b612191212d564c5bb0a14b5b9c4796b76454276a4d28d9b288".into(),
                inside: Some("aria2c.exe"),
            }),
        }
    }
}

/// The sum of `file` in a "sha256  name" list.
fn sum_of(list: &str, file: &str) -> Option<String> {
    list.lines().find_map(|l| {
        let (sum, name) = l.split_once(char::is_whitespace)?;
        (name.trim().trim_start_matches('*') == file && sum.len() == 64).then(|| sum.to_lowercase())
    })
}

fn json(client: &ureq::Agent, ctl: &Ctl, url: &str) -> Result<serde_json::Value, Stop> {
    let text = http::fetch(client, url, 4 << 20, ctl, &|_| {})?;
    serde_json::from_slice(&text).map_err(|e| Stop::Failed(e.to_string()))
}

fn github(
    client: &ureq::Agent,
    ctl: &Ctl,
    repo: &str,
    file: &str,
    inside: Option<&'static str>,
) -> Result<Source, Stop> {
    let release = json(client, ctl, &format!("https://api.github.com/repos/{repo}/releases/latest"))?;
    let assets = release["assets"].as_array().cloned().unwrap_or_default();
    let asset = assets.iter().find(|a| a["name"] == file);
    let digest = asset.and_then(|a| a["digest"].as_str()).and_then(|d| d.strip_prefix("sha256:"));
    let url = asset.and_then(|a| a["browser_download_url"].as_str());
    let (Some(url), Some(digest)) = (url, digest) else {
        return failed(format!("{repo}: {}", t("no file with a checksum in the release", "в выпуске нет файла с контрольной суммой")));
    };
    if !url.starts_with(&format!("https://github.com/{repo}/releases/download/")) {
        return failed("unexpected address in the release");
    }
    let version = release["tag_name"].as_str().unwrap_or("").to_string();
    Ok(Source { version, url: url.into(), sha256: digest.to_lowercase(), inside })
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Full path of a program in PATH.
pub fn in_path(name: &str) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).filter(|d| d.is_absolute()).map(|d| d.join(&file)).find(|p| p.is_file())
}

/// Path of a tool, downloading or refreshing it first. `fresh`: look for a
/// new version even if that was done lately.
pub fn ensure(
    tool: Tool,
    dir: &Path,
    client: &ureq::Agent,
    fresh: bool,
    ctl: &Ctl,
    report: Report,
) -> Result<PathBuf, Stop> {
    if tool == Tool::Aria2 && !cfg!(windows) {
        // There are no official builds for Linux.
        return in_path("aria2c").ok_or_else(|| {
            let text = t(
                "torrents and FTP need aria2: install the aria2 package",
                "для торрентов и FTP нужен aria2: установите пакет aria2",
            );
            Stop::Failed(text.into())
        });
    }
    // Two downloads may want the same tool at once.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = lock(&ONE);
    let (path, stamp_file) = (dir.join(tool.file()), dir.join(format!("{}.json", tool.name())));
    let stamp: Stamp = std::fs::read(&stamp_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let have = !stamp.version.is_empty() && file_sum(&path).is_some_and(|sum| sum == stamp.sha256);
    let recent = now().saturating_sub(stamp.checked) < CHECK_EVERY.as_secs();
    let updates = matches!(tool, Tool::YtDlp | Tool::GalleryDl);
    if have && !fresh && (recent || !updates) {
        return Ok(path);
    }
    let note = format!("{} {}…", t("getting", "скачивается"), tool.name());
    let told = |p: Progress| report(Progress { note: note.clone(), title: String::new(), ..p });
    match refresh(tool, &path, &stamp, have, client, ctl, &told) {
        Ok((version, sha256)) => {
            let json = serde_json::to_vec(&Stamp { version, sha256, checked: now() }).unwrap_or_default();
            write_private(&stamp_file, &json)?;
            Ok(path)
        }
        // The one at hand still works when the check does not.
        Err(Stop::Failed(_)) if have && !fresh => Ok(path),
        Err(stop) => Err(stop),
    }
}

fn file_sum(path: &Path) -> Option<String> {
    let (mut file, mut hash, mut buf) = (std::fs::File::open(path).ok()?, sha2::Sha256::new(), vec![0; 128 * 1024]);
    loop {
        match std::io::Read::read(&mut file, &mut buf) {
            Ok(0) => break,
            Ok(n) => hash.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    Some(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn refresh(
    tool: Tool,
    path: &Path,
    stamp: &Stamp,
    have: bool,
    client: &ureq::Agent,
    ctl: &Ctl,
    report: Report,
) -> Result<(String, String), Stop> {
    let source = tool.find_source(client, ctl)?;
    if have && source.version == stamp.version {
        return Ok((source.version, stamp.sha256.clone()));
    }
    report(Progress::default());
    let data = http::fetch(client, &source.url, MAX, ctl, report)?;
    let sum: String = sha2::Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    if sum != source.sha256 {
        return failed(format!("{}: {}", tool.name(), t("the checksum does not match", "контрольная сумма не совпала")));
    }
    let data = match source.inside {
        Some(file) => from_zip(&data, file)?,
        None => data,
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let sum = sha2::Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    let new = path.with_extension("new");
    std::fs::write(&new, &data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))?;
    }
    if let Err(e) = std::fs::rename(&new, path) {
        // Windows does not replace a running program: the next time then.
        let _ = std::fs::remove_file(&new);
        return Err(e.into());
    }
    Ok((source.version, sum))
}

fn from_zip(data: &[u8], file: &str) -> Result<Vec<u8>, Stop> {
    use std::io::Read as _;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data)).map_err(|e| Stop::Failed(e.to_string()))?;
    for i in 0..zip.len() {
        let f = zip.by_index(i).map_err(|e| Stop::Failed(e.to_string()))?;
        if f.is_file() && f.name().is_ok_and(|n| n.rsplit('/').next() == Some(file)) {
            let mut out = Vec::new();
            f.take(MAX * 2).read_to_end(&mut out)?;
            return Ok(out);
        }
    }
    failed(format!("{file} is not in the archive"))
}

/// A command without a console window, in a process group of its own.
pub fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    cmd
}

/// Ends a program with everything it started: yt-dlp and gallery-dl unpack
/// themselves and work in a second process.
pub fn end(child: &mut std::process::Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let id = child.id();
    #[cfg(windows)]
    let mut kill = {
        let mut c = command(&system32("taskkill.exe"));
        c.args(["/T", "/F", "/PID", &id.to_string()]);
        c
    };
    #[cfg(unix)]
    let mut kill = {
        let mut c = command(Path::new("/bin/kill"));
        c.args(["-TERM", "--", &format!("-{id}")]);
        c
    };
    use std::process::Stdio;
    let _ = kill.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    for _ in 0..20 {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    #[cfg(unix)]
    {
        // The process group may still hold grandchildren that ignore TERM.
        let mut kill = command(Path::new("/bin/kill"));
        kill.args(["-KILL", "--", &format!("-{id}")]);
        let _ = kill.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
pub fn system32(file: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    root.join("System32").join(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_checksum_lists() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let list = format!("{a}  gallery-dl.bin\n{b} *gallery-dl.exe\nshort  x\n");
        assert_eq!(sum_of(&list, "gallery-dl.exe"), Some("b".repeat(64)));
        assert_eq!(sum_of(&list, "gallery-dl.bin"), Some(a));
        assert_eq!(sum_of(&list, "x"), None);
    }

    #[test]
    #[ignore = "downloads the real programs"]
    fn gets_the_real_tools() {
        let dir = std::env::temp_dir().join(format!("folderfox-tools-{}", std::process::id()));
        let client = http::client("").unwrap();
        for tool in [Tool::YtDlp, Tool::GalleryDl, Tool::Deno] {
            let path = ensure(tool, &dir, &client, false, &Ctl::default(), &|_| {}).unwrap();
            let out = command(&path).arg("--version").output().unwrap();
            assert!(out.status.success(), "{}", tool.name());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
