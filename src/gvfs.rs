//! GVfs (GNOME virtual filesystem) on Linux through the `gio` tool:
//! network and device locations given as URIs (smb://, sftp://, ftp://,
//! dav://, afp://, mtp://, nfs://...) are mounted with `gio mount` and then
//! opened through their FUSE path under /run/user/<uid>/gvfs, so copying,
//! dragging and previews work as on any folder. Locations that are only
//! browsed (network:///, smb://server/ with its shares, trash:///,
//! recent:///) are listed with `gio list`.
//!
//! Elsewhere every function reports that GVfs is not available.

use std::io;
use std::path::{Path, PathBuf};

use crate::fs::Entry;
use crate::i18n::{tr, trf};

/// Login for a mount that asks for one.
#[derive(Clone, Default)]
#[cfg_attr(windows, allow(dead_code))]
pub struct Login {
    pub user: String,
    pub domain: String,
    pub password: String,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login")
            .field("user", &self.user)
            .field("domain", &self.domain)
            .field("password", &"<hidden>")
            .finish()
    }
}

#[derive(Debug)]
#[cfg_attr(windows, allow(dead_code))]
pub enum MountError {
    /// The server wants a user name and/or password.
    NeedsLogin,
    Failed(String),
}

/// Schemes mounted as a whole.
const MOUNTED: &[&str] = &[
    "smb", "sftp", "ssh", "ftp", "ftps", "dav", "davs", "afp", "mtp", "nfs", "gphoto2", "afc", "google-drive",
    "onedrive", "admin",
];
/// Schemes only browsed.
const BROWSED: &[&str] = &["network", "trash", "recent", "computer", "burn"];

/// "smb://nas/media" → ("smb", "nas/media"); also "trash:///".
fn split(path: &Path) -> Option<(String, String)> {
    let text = path.to_str()?;
    let (scheme, rest) = text.split_once(':')?;
    if scheme.len() < 2 || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '+') {
        return None;
    }
    let rest = rest.strip_prefix("//")?;
    Some((scheme.to_ascii_lowercase(), rest.trim_start_matches('/').to_string()))
}

/// A GVfs network/virtual scheme URI (`smb://`, `sftp://`, `network:///`, etc.),
/// excluding FolderFox's dedicated locations (`trash:///`, `recent:///`,
/// `disk:///`, `downloads:///`, `git:///`). Works identically on every OS so
/// [`crate::location::Location::parse`] stays platform-consistent.
pub fn is_scheme_uri(path: &Path) -> bool {
    split(path).is_some_and(|(s, _)| {
        s != "trash"
            && s != "recent"
            && (MOUNTED.contains(&s.as_str()) || BROWSED.contains(&s.as_str()))
    })
}

/// A GVfs URI rather than a file system path.
#[allow(clippy::disallowed_methods)]
pub fn is_uri(path: &Path) -> bool {
    // The Recycle Bin is a virtual folder on every system.
    crate::trash::is_trash(path)
        || crate::disk_usage::is_page(path)
        || crate::downloads_ui::is_page(path)
        || crate::git_ui::is_page(path)
        || !cfg!(windows)
        && split(path).is_some_and(|(s, _)| MOUNTED.contains(&s.as_str()) || BROWSED.contains(&s.as_str()))
}

/// Listed with `gio list` rather than mounted: browse-only schemes and an
/// SMB server without a share (its list of shares).
#[allow(clippy::disallowed_methods)]
pub fn is_browsed(path: &Path) -> bool {
    if crate::disk_usage::is_page(path)
        || crate::downloads_ui::is_page(path)
        || crate::git_ui::is_page(path)
    {
        return true;
    }
    match split(path) {
        Some((s, _)) if BROWSED.contains(&s.as_str()) => true,
        Some((s, rest)) if s == "smb" => !rest.trim_end_matches('/').contains('/'),
        _ => false,
    }
}

/// Mounts `uri` (if needed) and returns its FUSE folder. Blocks: call it
/// off the UI thread. With `login` the prompts of `gio mount` are answered.
pub fn resolve(uri: &Path, login: Option<&Login>) -> Result<PathBuf, MountError> {
    // sftp:// through sshfs when installed: it runs in our environment, so
    // the ssh-agent and the whole ~/.ssh/config apply (GVfs' daemon often
    // has neither).
    if cfg!(target_os = "linux") && crate::sshfs::available()
        && let Some(mut t) = uri.to_str().and_then(crate::sshfs::parse) {
            if let Some(l) = login.filter(|l| !l.user.is_empty()) {
                if !crate::sshfs::valid_user(&l.user) {
                    return Err(MountError::Failed(tr("Некорректное имя пользователя").into()));
                }
                t.user = Some(l.user.clone());
            }
            let password = login.map(|l| l.password.as_str()).filter(|p| !p.is_empty());
            return crate::sshfs::mount(&t, password);
        }
    // sftp://alias → sftp://user@host:port with the ~/.ssh/config values.
    let rewritten = uri.to_str().and_then(|t| crate::sshconfig::rewrite_uri(t, &crate::sshconfig::hosts())).map(PathBuf::from);
    let uri = rewritten.as_deref().unwrap_or(uri);
    if let Some(path) = imp::local_path(uri) {
        return Ok(path);
    }
    if let Some(u) = uri.to_str()
        && !crate::portable_props::probe_uri_reachable(u, std::time::Duration::from_secs(2))
    {
        return Err(MountError::Failed(tr("Сетевой сервер не отвечает").into()));
    }
    imp::mount(uri, login)?;
    imp::local_path(uri).ok_or_else(|| MountError::Failed(tr("Подключено, но папка GVfs не найдена").into()))
}

/// Disconnects a GVfs location (URI or a path inside its FUSE folder).
pub fn unmount(target: &Path) -> Result<(), String> {
    if crate::sshfs::is_ours(target) {
        return crate::sshfs::unmount(target);
    }
    imp::unmount(target)
}

/// Entries of a browsed location; children carry their URI in `full`, so
/// opening one browses or mounts it.
pub fn list(uri: &Path) -> io::Result<Vec<Entry>> {
    imp::list(uri)
}

/// Whether the login form should ask for a Windows domain.
pub fn wants_domain(uri: &Path) -> bool {
    split(uri).is_some_and(|(s, _)| s == "smb")
}

/// Short text for a failed connection.
pub fn describe(e: &MountError) -> String {
    match e {
        MountError::NeedsLogin => tr("Нужен логин и пароль").to_string(),
        MountError::Failed(text) => trf("Не удалось подключиться: {}", &[text]),
    }
}

type GioListRow = (String, u64, bool, Option<u64>, Option<String>);

/// One line of `gio list -l`: name, size, (type), then `attr=value` fields
/// separated by tabs. Returns (name, size, is_dir, modified, target uri).
#[cfg_attr(windows, allow(dead_code))]
fn parse_list_line(line: &str) -> Option<GioListRow> {
    let mut fields = line.split('\t');
    let name = fields.next()?.to_string();
    let size = fields.next()?.trim().parse().unwrap_or(0);
    let kind = fields.next()?.trim().trim_matches(['(', ')']);
    let mut modified = None;
    let mut target = None;
    for f in fields {
        if let Some(v) = f.strip_prefix("time::modified=") {
            modified = v.trim().parse().ok();
        } else if let Some(v) = f.strip_prefix("standard::target-uri=") {
            target = Some(v.trim().to_string()).filter(|v| !v.is_empty());
        }
    }
    let is_dir = matches!(kind, "directory" | "mountable" | "shortcut");
    (!name.is_empty()).then_some((name, size, is_dir, modified, target))
}

#[cfg(not(windows))]
mod imp {
    use super::{Login, MountError, parse_list_line};
    use crate::fs::Entry;
    use crate::i18n::{tr, trf};
    use std::io::{self, Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant, UNIX_EPOCH};

    fn gio() -> Command {
        let mut c = Command::new("gio");
        c.env("LC_ALL", "C");
        c
    }

    fn missing() -> String {
        tr("Нет программы gio (пакет libglib2.0-bin / glib2): без неё GVfs недоступен").into()
    }

    /// The FUSE path of a mounted location, from `gio info`.
    pub fn local_path(uri: &Path) -> Option<PathBuf> {
        let out = gio().args(["info", "-a", "standard::name", "--"]).arg(uri).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines()
            .find_map(|l| l.strip_prefix("local path:"))
            .map(|p| PathBuf::from(p.trim()))
            .filter(|p| p.exists())
    }

    fn stop(child: &mut std::process::Child) {
        let _ = child.kill();
        let _ = child.wait();
    }

    /// `gio mount`, answering its prompts with `login`. Without a login any
    /// prompt means the server wants one.
    pub fn mount(uri: &Path, login: Option<&Login>) -> Result<(), MountError> {
        let mut child = gio()
            .args(["mount", "--"])
            .arg(uri)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| MountError::Failed(missing()))?;
        let mut stdin = child.stdin.take();
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let err_reader = std::thread::spawn(move || {
            let mut err = String::new();
            let _ = stderr.read_to_string(&mut err);
            err
        });
        // Prompts come without a newline: read what arrives, look at the tail.
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        let started = Instant::now();
        let mut seen = String::new();
        let mut answered = 0usize;
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(chunk) => {
                    seen.push_str(&String::from_utf8_lossy(&chunk));
                    let tail = seen.trim_end();
                    let last = tail.rsplit('\n').next().unwrap_or(tail).trim().to_lowercase();
                    // gio prints "User [x]:", "Domain [x]:", "Password:" and,
                    // before them, a message that also ends with ':'.
                    let prompt = ["user", "domain", "password"].iter().any(|p| last.starts_with(p));
                    if tail.ends_with(':') && !prompt && last.contains("choice") {
                        // A question (an unknown host key...): not ours to answer.
                        stop(&mut child);
                        return Err(MountError::Failed(trf(
                            "Сервер задал вопрос, подключитесь один раз в терминале (gio mount): {}",
                            &[&last],
                        )));
                    }
                    if tail.ends_with(':') && prompt {
                        let Some(login) = login else {
                            stop(&mut child);
                            return Err(MountError::NeedsLogin);
                        };
                        // Many rounds mean the answers were refused.
                        answered += 1;
                        if answered > 6 {
                            stop(&mut child);
                            return Err(MountError::Failed(tr("Неверный логин или пароль").into()));
                        }
                        let clean = |s: &str| s.replace(['\r', '\n', '\0'], "");
                        let answer = if last.starts_with("password") {
                            clean(&login.password)
                        } else if last.starts_with("domain") {
                            clean(&login.domain)
                        } else {
                            clean(&login.user)
                        };
                        if let Some(stdin) = stdin.as_mut() {
                            let _ = writeln!(stdin, "{answer}");
                        }
                        seen.clear();
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if started.elapsed() > Duration::from_secs(60) {
                        stop(&mut child);
                        return Err(MountError::Failed(tr("Сервер не ответил за минуту").into()));
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
        }
        drop(stdin.take());
        let status = child.wait().map_err(|e| MountError::Failed(e.to_string()))?;
        let err = err_reader.join().unwrap_or_default();
        let err = err.trim();
        // Mounting what is mounted already is fine.
        if status.success() || err.contains("already mounted") {
            Ok(())
        } else if login.is_none() && (err.contains("assword") || err.contains("ermission denied")) {
            Err(MountError::NeedsLogin)
        } else if err.is_empty() {
            Err(MountError::Failed(tr("Не удалось подключиться").into()))
        } else {
            Err(MountError::Failed(err.to_string()))
        }
    }

    pub fn unmount(target: &Path) -> Result<(), String> {
        let out = gio().args(["mount", "-u", "--"]).arg(target).output().map_err(|_| missing())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    pub fn list(uri: &Path) -> io::Result<Vec<Entry>> {
        let out = gio()
            .args(["list", "-l", "-h", "-a", "standard::type,standard::size,time::modified,standard::target-uri", "--"])
            .arg(uri)
            .output()
            .map_err(|_| io::Error::other(missing()))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(io::Error::other(if err.is_empty() { tr("Не удалось открыть").to_string() } else { err }));
        }
        let base = uri.to_string_lossy().trim_end_matches('/').to_string();
        let child_uri = |name: &str| {
            if base.ends_with(':') {
                format!("{base}///{name}")
            } else {
                format!("{base}/{name}")
            }
        };
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(parse_list_line)
            .map(|(name, size, is_dir, modified, target)| {
                let full = target.unwrap_or_else(|| child_uri(&name));
                let modified = modified.map(|s| UNIX_EPOCH + Duration::from_secs(s));
                let mut e = Entry::new(name.clone(), is_dir, name.starts_with('.'), size, modified);
                e.set_full(Some(PathBuf::from(full)));
                e
            })
            .collect())
    }
}

#[cfg(windows)]
mod imp {
    use super::{Login, MountError};
    use crate::fs::Entry;
    use crate::i18n::tr;
    use std::io;
    use std::path::{Path, PathBuf};

    pub fn local_path(_: &Path) -> Option<PathBuf> {
        None
    }

    pub fn mount(_: &Path, _: Option<&Login>) -> Result<(), MountError> {
        Err(MountError::Failed(tr("GVfs есть только в Linux").into()))
    }

    pub fn unmount(_: &Path) -> Result<(), String> {
        Err(tr("GVfs есть только в Linux").into())
    }

    pub fn list(_: &Path) -> io::Result<Vec<Entry>> {
        Err(io::Error::other(tr("GVfs есть только в Linux")))
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[test]
    fn tells_uris_apart() {
        if cfg!(windows) {
            return;
        }
        assert!(is_uri(Path::new("smb://nas/media")));
        assert!(is_uri(Path::new("trash:///")));
        assert!(is_uri(Path::new("sftp://user@host/home")));
        assert!(!is_uri(Path::new("/home/user")));
        assert!(!is_uri(Path::new("folderfox:home")));
        assert!(!is_uri(Path::new("http://example.com")));
        assert!(is_browsed(Path::new("smb://nas/")));
        assert!(is_browsed(Path::new("smb://nas")));
        assert!(!is_browsed(Path::new("smb://nas/media")));
        assert!(is_browsed(Path::new("network:///")));
        assert!(!is_browsed(Path::new("sftp://host/")));
    }

    #[test]
    fn virtual_git_page_is_uri_and_browsed_everywhere() {
        let p = crate::git_ui::page(Path::new("/tmp/demo/repo"));
        assert!(is_uri(&p));
        assert!(is_browsed(&p));
        assert!(is_uri(Path::new(crate::git_ui::URI)));
        assert!(is_browsed(Path::new(crate::git_ui::URI)));
    }

    #[test]
    fn parses_gio_list() {
        let line = "media\t0\t(mountable)\tstandard::type=6\tstandard::target-uri=smb://nas/media/";
        let (name, size, dir, _, target) = parse_list_line(line).unwrap();
        assert_eq!((name.as_str(), size, dir), ("media", 0, true));
        assert_eq!(target.as_deref(), Some("smb://nas/media/"));
        let line = "a.txt\t42\t(regular)\ttime::modified=1700000000";
        let (name, size, dir, modified, target) = parse_list_line(line).unwrap();
        assert_eq!((name.as_str(), size, dir, modified), ("a.txt", 42, false, Some(1_700_000_000)));
        assert!(target.is_none());
        assert!(parse_list_line("").is_none());
    }
}
