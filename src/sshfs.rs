//! `sftp://` and `ssh://` through sshfs when it is installed (Linux).
//!
//! GVfs runs ssh inside its own daemon, which usually lacks the session's
//! ssh-agent (`SSH_AUTH_SOCK`) and so ignores loaded keys. sshfs is started
//! by FolderFox itself: it inherits our environment and reads the whole
//! `~/.ssh/config` (aliases, IdentityFile, ProxyJump...). The remote root is
//! mounted once per `[user@]host[:port]` under
//! `$XDG_RUNTIME_DIR/folderfox-sshfs/` and reused for every path on that host.

use std::path::{Path, PathBuf};

/// A parsed `sftp://[user@]host[:port]/path`.
#[derive(Debug, PartialEq)]
pub struct Target {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    /// Absolute remote path, "/" when the URI has none.
    pub path: String,
}

/// Parses an sftp:// or ssh:// URI; `None` for other schemes or unsafe parts
/// (a host or user starting with '-' would be read by ssh as an option).
pub fn parse(uri: &str) -> Option<Target> {
    let rest = uri.strip_prefix("sftp://").or_else(|| uri.strip_prefix("ssh://"))?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (user, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(decode(u)?), h),
        None => (None, authority),
    };
    let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
        let (h, tail) = v6.split_once(']')?;
        let port = match tail.strip_prefix(':') {
            Some(p) => Some(p.parse().ok()?),
            None if tail.is_empty() => None,
            None => return None,
        };
        (h.to_string(), port)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p.parse().ok()?)),
            None => (hostport.to_string(), None),
        }
    };
    if !valid_host(&host) || user.as_deref().is_some_and(|u| !valid_user(u)) {
        return None;
    }
    let path = decode(path)?;
    if path.contains('\0')
        || path.contains('\\')
        || Path::new(&path).components().any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    let path = if path.is_empty() { "/".to_string() } else { path };
    Some(Target { user, host, port, path })
}

/// Strict validation for sshfs user names: no leading `-` (option injection),
/// no path/delimiter characters (`:`, `/`, `\`, `@`), no `.`/`..`, no whitespace/control chars.
pub fn valid_user(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s != "."
        && s != ".."
        && !s.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, ':' | '/' | '\\' | '@' | '\0'))
}

/// Strict validation for sshfs host names (plain DNS/IPv4/IPv6): no leading `-`,
/// no `.`/`..`, no path separators, no whitespace/control chars.
pub fn valid_host(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s != "."
        && s != ".."
        && !s.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | '@' | '\0'))
}

/// Percent-decoding; `None` for broken escapes or non-UTF-8 results.
fn decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Folder holding FolderFox's sshfs mounts.
fn base() -> Option<PathBuf> {
    let run = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).or_else(dirs::runtime_dir)?;
    Some(run.join("folderfox-sshfs"))
}

/// Inside one of FolderFox's sshfs mounts.
pub fn is_ours(path: &Path) -> bool {
    base().is_some_and(|b| path.starts_with(&b) && path != b)
}

/// Whether the `sshfs` command exists.
pub fn available() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| crate::util::find_executable("sshfs").is_some())
}

/// Folder name for a target: "user@host_port", safe as one path component.
fn label(t: &Target) -> String {
    let mut s = String::new();
    if let Some(u) = &t.user {
        s.push_str(u);
        s.push('@');
    }
    s.push_str(&t.host);
    if let Some(p) = t.port {
        s.push_str(&format!("_{p}"));
    }
    s.chars().map(|c| if c == '/' || c == '\0' { '_' } else { c }).collect()
}

/// sshfs arguments for `t` mounted at `mp`.
fn args(t: &Target, mp: &Path, password: bool) -> Vec<std::ffi::OsString> {
    let mut remote = String::new();
    if let Some(u) = &t.user {
        remote.push_str(u);
        remote.push('@');
    }
    if t.host.contains(':') {
        remote.push_str(&format!("[{}]", t.host));
    } else {
        remote.push_str(&t.host);
    }
    remote.push_str(":/");
    let mut a: Vec<std::ffi::OsString> = vec![remote.into(), mp.into()];
    if let Some(p) = t.port {
        a.push("-p".into());
        a.push(p.to_string().into());
    }
    a.push("-o".into());
    a.push("reconnect,ServerAliveInterval=15,ServerAliveCountMax=3".into());
    a.push("-o".into());
    // No terminal to ask on: with a password from the login dialog read it
    // from stdin, otherwise keys/agent only and fail instead of hanging.
    a.push(if password { "password_stdin" } else { "BatchMode=yes" }.into());
    a
}

#[cfg(target_os = "linux")]
fn mounted(mp: &Path) -> bool {
    std::fs::read_to_string("/proc/mounts")
        .map(|m| m.lines().any(|l| l.split(' ').nth(1).is_some_and(|p| Path::new(&p.replace("\\040", " ")) == mp)))
        .unwrap_or(false)
}
#[cfg(not(target_os = "linux"))]
fn mounted(_: &Path) -> bool {
    false
}

/// Mounts the host (once) and returns the local folder of `t.path`.
pub fn mount(t: &Target, password: Option<&str>) -> Result<PathBuf, crate::gvfs::MountError> {
    use crate::gvfs::MountError;
    use crate::i18n::{tr, trf};
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    if !valid_host(&t.host) || t.user.as_deref().is_some_and(|u| !valid_user(u)) {
        return Err(MountError::Failed(tr("Некорректное имя сервера или пользователя").into()));
    }
    let base = base().ok_or_else(|| MountError::Failed(tr("нет XDG_RUNTIME_DIR").into()))?;
    let lbl = label(t);
    if lbl.is_empty() || lbl == "." || lbl == ".." || lbl.contains('/') || lbl.contains('\\') {
        return Err(MountError::Failed(tr("Некорректное имя точки монтирования").into()));
    }
    let mp = base.join(&lbl);
    if mp.parent() != Some(base.as_path()) {
        return Err(MountError::Failed(tr("Некорректное имя точки монтирования").into()));
    }
    let inside = |mp: &Path| mp.join(t.path.trim_start_matches('/'));
    if mounted(&mp) {
        return Ok(inside(&mp));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&base);
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&mp);
    }
    let mut child = Command::new("sshfs")
        .env("LC_ALL", "C")
        .args(args(t, &mp, password.is_some()))
        .stdin(if password.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| MountError::Failed(e.to_string()))?;
    if let (Some(pw), Some(mut stdin)) = (password, child.stdin.take()) {
        let _ = stdin.write_all(pw.as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    let mut stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.take(64 * 1024).read_to_string(&mut s);
        }
        s
    });
    // sshfs goes to the background once mounted; a stuck login is killed.
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() > Duration::from_secs(30) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    if status.is_some_and(|s| s.success()) && mounted(&mp) {
        return Ok(inside(&mp));
    }
    let err = if status.is_none() {
        String::new()
    } else {
        reader.join().unwrap_or_default()
    };
    let _ = std::fs::remove_dir(&mp);
    let low = err.to_lowercase();
    if low.contains("permission denied") && password.is_none() {
        return Err(MountError::NeedsLogin);
    }
    if low.contains("host key verification failed") {
        return Err(MountError::Failed(trf(
            "ключ сервера ещё не известен: подключитесь один раз в терминале (ssh {})",
            &[&t.host],
        )));
    }
    let text = err.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("").to_string();
    Err(MountError::Failed(if status.is_none() {
        tr("время ожидания истекло").into()
    } else if text.is_empty() {
        tr("sshfs завершился с ошибкой").into()
    } else {
        text
    }))
}

/// Unmounts FolderFox's sshfs mount containing `target`.
pub fn unmount(target: &Path) -> Result<(), String> {
    let base = base().ok_or("no runtime dir")?;
    let name = target.strip_prefix(&base).ok().and_then(|r| r.components().next()).ok_or("not an sshfs mount")?;
    let mp = base.join(name.as_os_str());
    let mut last = String::new();
    for tool in ["fusermount3", "fusermount"] {
        match std::process::Command::new(tool).arg("-u").arg(&mp).output() {
            Ok(out) if out.status.success() => {
                let _ = std::fs::remove_dir(&mp);
                return Ok(());
            }
            Ok(out) => last = String::from_utf8_lossy(&out.stderr).trim().to_string(),
            Err(_) => continue,
        }
    }
    Err(if last.is_empty() { "fusermount not found".into() } else { last })
}

#[cfg(test)]
mod tests {
    use super::{Target, args, label, parse, valid_host, valid_user};

    #[test]
    fn rejects_option_injection_and_dotdot_hosts() {
        assert!(parse("sftp://../").is_none());
        assert!(parse("sftp://./").is_none());
        assert!(parse("sftp://-oProxyCommand=id@host/").is_none());
        assert!(parse("sftp://user:bad@host/").is_none());
        assert!(!valid_user("-oProxyCommand=id"));
        assert!(!valid_user(".."));
        assert!(!valid_user("a:b"));
        assert!(!valid_host(".."));
        assert!(!valid_host("-host"));
        assert!(valid_user("alice"));
        assert!(valid_host("example.com"));
        assert!(valid_host("2001:db8::1"));
    }
    use std::path::Path;

    #[test]
    fn parses_uris() {
        assert_eq!(
            parse("sftp://me@box:2222/srv/a%20b"),
            Some(Target { user: Some("me".into()), host: "box".into(), port: Some(2222), path: "/srv/a b".into() })
        );
        assert_eq!(parse("ssh://alias").unwrap().path, "/");
        assert_eq!(parse("sftp://[::1]:22/x").unwrap().host, "::1");
        assert!(parse("sftp://-oProxyCommand=x/").is_none());
        assert!(parse("sftp://u@-h/").is_none());
        assert!(parse("smb://a/b").is_none());
        assert!(parse("sftp://h:notaport/").is_none());
    }

    #[test]
    fn builds_arguments() {
        let t = parse("sftp://me@[::1]:22/x").unwrap();
        let a = args(&t, Path::new("/m"), false);
        assert_eq!(a[0], "me@[::1]:/");
        assert!(a.iter().any(|x| x == "BatchMode=yes"));
        assert_eq!(label(&t), "me@::1_22");
    }

    #[test]
    fn parse_rejects_traversal_and_option_injection() {
        assert!(parse("sftp://box/../../etc/passwd").is_none());
        assert!(parse("sftp://box/%2e%2e/etc").is_none());
        assert!(parse("sftp://-oStrictHostKeyChecking=no/srv").is_none());
        assert!(parse("sftp://-oProxyCommand=id@box/srv").is_none());
    }
}
