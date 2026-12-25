//! Cross-platform FTP client (`suppaftp`). `ftp://` is plaintext; `ftps://` is explicit FTPS
//! (AUTH TLS) with certificate verification and never falls back to plaintext.

use std::path::Path;

use std::sync::Arc;

use suppaftp::list::File as FtpFile;
use suppaftp::types::FileType;
use suppaftp::{FtpStream, RustlsConnector, RustlsFtpStream, rustls};

use crate::{CANCELLED, CloudProfile, Progress, ProgressReader, RemoteEntry, copy_with};

/// Parsed endpoint: `host:port`, bare host (for TLS server name) and whether
/// explicit FTPS (`AUTH TLS`) was requested.
#[derive(Debug, PartialEq, Eq)]
struct Target {
    addr: String,
    host: String,
    tls: bool,
}

fn parse_target(endpoint: &str) -> Target {
    let e = endpoint.trim();
    let lower = e.to_ascii_lowercase();
    let (tls, rest) = if lower.starts_with("ftps://") {
        (true, e.get(7..).unwrap_or(e))
    } else if lower.starts_with("ftp://") {
        (false, e.get(6..).unwrap_or(e))
    } else {
        (false, e)
    };
    let hostport = rest.split('/').next().unwrap_or("");
    let hostport = hostport.rsplit('@').next().unwrap_or(hostport);
    let host = match hostport.rsplit_once(':') {
        Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => hostport,
    };
    let host = host.trim_matches(['[', ']']).to_string();
    let addr = if hostport.contains(':') && !hostport.ends_with(']') && hostport.rsplit_once(':').is_some_and(|(_, p)| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty()) {
        hostport.to_string()
    } else {
        format!("{hostport}:21")
    };
    Target { addr, host, tls }
}

#[allow(deprecated)] // ring is required to keep aws-lc-rs out of the build
fn tls_connector() -> RustlsConnector {
    crate::ensure_tls_provider();
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    RustlsConnector::from(Arc::new(cfg))
}

/// Plain FTP or explicit FTPS connection behind one type.
enum Conn {
    Plain(FtpStream),
    Tls(RustlsFtpStream),
}

macro_rules! on_conn {
    ($c:expr, $f:ident => $body:expr) => {
        match $c {
            Conn::Plain($f) => $body,
            Conn::Tls($f) => $body,
        }
    };
}

/// Idle limit of a data connection: no byte for this long fails the transfer.
const DATA_IDLE: std::time::Duration = std::time::Duration::from_secs(30);
/// Poll step of a data read, so that cancel is noticed within seconds.
const DATA_POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// Passive data connection with a connect timeout and short read / long write
/// timeouts (reads are retried by [`IdleReader`] until [`DATA_IDLE`]).
fn data_stream(addr: std::net::SocketAddr) -> suppaftp::FtpResult<std::net::TcpStream> {
    let s = std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(20))
        .map_err(suppaftp::FtpError::ConnectionError)?;
    let _ = s.set_read_timeout(Some(DATA_POLL));
    let _ = s.set_write_timeout(Some(DATA_IDLE));
    Ok(s)
}

/// Reads a data connection, retrying short timeouts so that cancel is polled;
/// fails after [`DATA_IDLE`] without data.
struct IdleReader<'a, R> {
    inner: R,
    progress: &'a dyn Progress,
}

impl<R: std::io::Read> std::io::Read for IdleReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut idle = std::time::Duration::ZERO;
        loop {
            match self.inner.read(buf) {
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    if self.progress.cancelled() {
                        return Err(std::io::Error::other(CANCELLED));
                    }
                    idle += DATA_POLL;
                    if idle >= DATA_IDLE {
                        return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "FTP data connection timed out"));
                    }
                }
                other => return other,
            }
        }
    }
}

/// Opens the control connection with a connect timeout and read/write
/// timeouts, so a dead server does not hang a job forever.
fn open_tcp(addr: &str) -> Result<std::net::TcpStream, String> {
    use std::net::ToSocketAddrs as _;
    let timeout = std::time::Duration::from_secs(20);
    let mut last = format!("FTP connect {addr}: no address");
    for sock in addr.to_socket_addrs().map_err(|e| format!("FTP connect {addr}: {e}"))? {
        match std::net::TcpStream::connect_timeout(&sock, timeout) {
            Ok(s) => {
                let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(60)));
                let _ = s.set_write_timeout(Some(std::time::Duration::from_secs(60)));
                return Ok(s);
            }
            Err(e) => last = format!("FTP connect {addr}: {e}"),
        }
    }
    Err(last)
}

fn connect(p: &CloudProfile) -> Result<Conn, String> {
    let t = parse_target(&p.endpoint);
    let user = if p.username.is_empty() { "anonymous" } else { p.username.as_str() };
    let pass = if p.secret.is_empty() { "folderfox@local" } else { p.secret.as_str() };
    let stream = open_tcp(&t.addr)?;
    let mut conn = if t.tls {
        let ftp = RustlsFtpStream::connect_with_stream(stream)
            .map_err(|e| format!("FTP connect {}: {e}", t.addr))?
            .passive_stream_builder(data_stream);
        // Certificate and host name are verified against the system-independent Mozilla root set.
        let ftp = ftp
            .into_secure(tls_connector(), &t.host)
            .map_err(|e| format!("FTPS TLS handshake with {} failed: {e}", t.host))?;
        Conn::Tls(ftp)
    } else {
        Conn::Plain(
            FtpStream::connect_with_stream(stream)
                .map_err(|e| format!("FTP connect {}: {e}", t.addr))?
                .passive_stream_builder(data_stream),
        )
    };
    on_conn!(&mut conn, ftp => ftp.login(user, pass).map_err(|e| format!("FTP login failed: {e}")))?;
    on_conn!(&mut conn, ftp => { let _ = ftp.transfer_type(FileType::Binary); });
    Ok(conn)
}

type PoolItem = (String, std::time::Instant, Conn);
static POOL: std::sync::Mutex<Vec<PoolItem>> = std::sync::Mutex::new(Vec::new());
const POOL_TTL: std::time::Duration = std::time::Duration::from_secs(20);
const POOL_MAX: usize = 6;

/// Identity of a connection: server, user and password (kept in memory only).
fn pool_key(p: &CloudProfile) -> String {
    format!("{}\0{}\0{}", p.endpoint, p.username, p.secret)
}

/// Drops idle pooled connections for `p` (called when an account is edited or removed).
pub(crate) fn evict(p: &CloudProfile) {
    let prefix = format!("{}\0{}\0", p.endpoint, p.username);
    POOL.lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(k, _, _)| !k.starts_with(&prefix));
}

/// A logged-in connection: an idle one of the pool when it still answers,
/// else a new one. Give it back with [`release`] after a clean operation;
/// a connection that failed is simply dropped.
fn acquire(p: &CloudProfile) -> Result<Conn, String> {
    let key = pool_key(p);
    loop {
        let item = {
            let mut g = POOL.lock().unwrap_or_else(|e| e.into_inner());
            g.retain(|(_, at, _)| at.elapsed() < POOL_TTL);
            g.iter().position(|(k, _, _)| *k == key).map(|i| g.remove(i))
        };
        let Some((_, _, mut conn)) = item else { return connect(p) };
        if on_conn!(&mut conn, f => f.noop()).is_ok() {
            return Ok(conn);
        }
    }
}

/// Keeps a healthy connection for the next operation.
fn release(p: &CloudProfile, conn: Conn) {
    let mut g = POOL.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= POOL_MAX {
        g.remove(0);
    }
    g.push((pool_key(p), std::time::Instant::now(), conn));
}

fn remote_full(p: &CloudProfile, rel: &str) -> String {
    let root = p.root_path.trim_matches('/');
    let rel = rel.trim_matches('/');
    match (root.is_empty(), rel.is_empty()) {
        (true, true) => "/".into(),
        (false, true) => format!("/{root}"),
        (true, false) => format!("/{rel}"),
        (false, false) => format!("/{root}/{rel}"),
    }
}

pub fn list(p: &CloudProfile, rel_path: &str) -> Result<Vec<RemoteEntry>, String> {
    list_inner(p, rel_path, false)
}

/// Like [`list`], but a line that cannot be understood is an error.
pub fn list_strict(p: &CloudProfile, rel_path: &str) -> Result<Vec<RemoteEntry>, String> {
    list_inner(p, rel_path, true)
}

/// A name that cannot be used as a path segment (it could smuggle FTP
/// commands or climb out of the folder).
fn bad_name(name: &str) -> bool {
    name.is_empty() || name == "." || name == ".." || name.contains(['\r', '\n', '\0', '/'])
}

fn list_inner(p: &CloudProfile, rel_path: &str, strict: bool) -> Result<Vec<RemoteEntry>, String> {
    let mut ftp = acquire(p)?;
    let dir = remote_full(p, rel_path);
    let lines = on_conn!(&mut ftp, f => f.list(Some(&dir)).map_err(|e| format!("FTP LIST error: {e}")))?;
    release(p, ftp);

    let rel_prefix = rel_path.trim_matches('/');
    let mut out = Vec::new();
    for line in lines {
        let Ok(f) = FtpFile::try_from(line.as_str()) else {
            // "total 12" and blank lines are noise; anything else is an item we cannot see.
            if strict && !line.trim().is_empty() && !line.trim_start().starts_with("total ") {
                return Err(format!("FTP: не удалось разобрать строку LIST: {}", line.trim()));
            }
            continue;
        };
        let name = f.name().to_string();
        if name == "." || name == ".." || name.is_empty() {
            continue;
        }
        if bad_name(&name) {
            if strict {
                return Err(format!("FTP: недопустимое имя в списке: {}", name.escape_debug()));
            }
            continue;
        }
        let is_dir = f.is_directory();
        let child_rel = if rel_prefix.is_empty() { name.clone() } else { format!("{rel_prefix}/{name}") };
        out.push(RemoteEntry {
            name,
            rel_path: child_rel,
            is_dir,
            size: if is_dir { 0 } else { f.size() as u64 },
            modified_unix: f
                .modified()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs() as i64)
                .filter(|&t| t > 0),
            remote_id: None,
            thumbnail_url: None,
            parent_id: None,
            media: None,
        });
    }
    Ok(out)
}

pub fn download(p: &CloudProfile, rel_path: &str, dest: &Path, progress: &dyn Progress) -> Result<(), String> {
    let mut ftp = acquire(p)?;
    let remote = remote_full(p, rel_path);
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let (mut out, guard) = crate::ExclusivePart::create(dest)?;
    let mut failure: Option<String> = None;
    let res = on_conn!(&mut ftp, f => {
        f.retr(&remote, |reader| {
            let mut idle = IdleReader { inner: reader, progress };
            match copy_with(&mut idle, &mut out, progress) {
                Ok(_) => Ok(()),
                Err(e) => {
                    failure = Some(e.clone());
                    Err(suppaftp::FtpError::ConnectionError(std::io::Error::other(e)))
                }
            }
        })
    });
    match (res, failure) {
        (_, Some(e)) => Err(e),
        (Err(e), None) => Err(format!("FTP RETR error: {e}")),
        (Ok(()), None) => {
            guard.keep();
            release(p, ftp);
            Ok(())
        }
    }
}

fn join_rel(dir: &str, name: &str) -> String {
    let dir = dir.trim_matches('/');
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

/// Uploads under a temporary name and renames it into place, so a failed or
/// cancelled upload never damages an existing file. With `overwrite` the old
/// file is removed only after the new one is complete.
pub fn put(
    p: &CloudProfile,
    src: &Path,
    remote_dir: &str,
    name: &str,
    overwrite: bool,
    progress: &dyn Progress,
) -> Result<(), String> {
    if bad_name(name) {
        return Err(format!("FTP: недопустимое имя: {}", name.escape_debug()));
    }
    let mut ftp = acquire(p)?;
    let remote = remote_full(p, &join_rel(remote_dir, name));
    let temp = remote_full(p, &join_rel(remote_dir, &format!(".folderfox-{}-{}.part", std::process::id(), crate::next_seq())));
    let file = std::fs::File::open(src).map_err(|e| e.to_string())?;
    let mut reader = ProgressReader::new(file, progress);
    let res = on_conn!(&mut ftp, c => {
        let r = (|| {
            c.put_file(&temp, &mut reader).map_err(|e| format!("FTP STOR error: {e}"))?;
            if overwrite {
                let _ = c.rm(&remote);
            } else {
                // RNTO replaces on many servers: check the target is free right
                // before the rename, so the temporary upload never shadows a
                // file that appeared while it was uploading.
                let dir = remote_full(p, remote_dir);
                let lines = c.list(Some(&dir)).map_err(|e| format!("FTP LIST error: {e}"))?;
                let taken = ftp_list_check_taken(&lines, name, None)?;
                if taken {
                    let _ = c.rm(&temp);
                    return Err(format!("FTP: «{name}» уже существует"));
                }
            }
            c.rename(&temp, &remote).map_err(|e| format!("FTP: загружено как {temp}, переименовать не удалось: {e}"))
        })();
        if matches!(&r, Err(e) if e.starts_with("FTP STOR") || e.starts_with("FTP LIST")) {
            // The connection may be dead or the upload failed before the rename:
            // this is best effort.
            let _ = c.rm(&temp);
        }
        r
    });
    if res.is_err() && progress.cancelled() {
        return Err(CANCELLED.into());
    }
    if res.is_ok() {
        release(p, ftp);
    }
    res
}

pub fn mkdir(p: &CloudProfile, parent_rel: &str, name: &str) -> Result<(), String> {
    let mut ftp = acquire(p)?;
    let remote = remote_full(p, &join_rel(parent_rel, name));
    on_conn!(&mut ftp, f => f.mkdir(&remote).map_err(|e| format!("FTP MKD error: {e}")))?;
    release(p, ftp);
    Ok(())
}

pub fn rename(p: &CloudProfile, rel_path: &str, new_name: &str) -> Result<(), String> {
    let (parent, _) = crate::split_rel(rel_path);
    move_to(p, rel_path, parent, new_name)
}

/// Case-insensitive name match for FTP collision checks (many FTP servers run
/// on Windows/FAT/exFAT where `RNTO` replaces a case-differing sibling).
/// `ignore_self` skips the source file itself so an in-place case-only rename
/// (`photo.jpg` -> `Photo.jpg`) still succeeds.
fn ftp_name_taken(existing: &str, target: &str, ignore_self: Option<&str>) -> bool {
    if ignore_self == Some(existing) && existing != target {
        return false;
    }
    existing == target || existing.to_lowercase() == target.to_lowercase()
}

/// Checks an FTP `LIST` output for collisions with `target`. Fails closed if
/// a non-header line cannot be parsed so `RNTO` never overwrites an entry that
/// failed to parse.
fn ftp_list_check_taken(lines: &[String], target: &str, ignore_self: Option<&str>) -> Result<bool, String> {
    for l in lines {
        let trimmed = l.trim();
        if trimmed.is_empty()
            || trimmed
                .strip_prefix("total ")
                .is_some_and(|rest| !rest.is_empty() && rest.trim().chars().all(|c| c.is_ascii_digit()))
        {
            continue;
        }
        let file = FtpFile::try_from(l.as_str())
            .map_err(|e| format!("FTP LIST parse error: {e}"))?;
        if ftp_name_taken(file.name(), target, ignore_self) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Server-side move (RNFR/RNTO) of `rel_path` into the folder `dest_dir` as
/// `new_name`. Refuses to replace anything: a taken target is an error.
pub fn move_to(p: &CloudProfile, rel_path: &str, dest_dir: &str, new_name: &str) -> Result<(), String> {
    if bad_name(new_name) {
        return Err(format!("FTP: недопустимое имя: {}", new_name.escape_debug()));
    }
    let mut ftp = acquire(p)?;
    let from = remote_full(p, rel_path);
    let to = remote_full(p, &join_rel(dest_dir, new_name));
    // RNTO replaces on many servers: check the target is free first.
    let (src_parent, src_name) = crate::split_rel(rel_path);
    let ignore_self = (src_parent.trim_matches('/') == dest_dir.trim_matches('/')).then_some(src_name);
    let (dir, name) = (remote_full(p, dest_dir), new_name.to_string());
    let lines = on_conn!(&mut ftp, f => f.list(Some(&dir)).map_err(|e| format!("FTP LIST error: {e}")))?;
    let taken = match ftp_list_check_taken(&lines, &name, ignore_self) {
        Ok(v) => v,
        Err(e) => {
            release(p, ftp);
            return Err(e);
        }
    };
    if taken {
        release(p, ftp);
        return Err(format!("FTP: «{name}» уже существует"));
    }
    on_conn!(&mut ftp, f => f.rename(&from, &to).map_err(|e| format!("FTP rename error: {e}")))?;
    release(p, ftp);
    Ok(())
}

/// Deletes a file, or a folder with everything inside (FTP only removes
/// empty folders, so the tree is emptied first).
pub fn delete(p: &CloudProfile, rel_path: &str, is_dir: bool) -> Result<(), String> {
    let mut ftp = acquire(p)?;
    let remote = remote_full(p, rel_path);
    let res: Result<(), suppaftp::FtpError> = on_conn!(&mut ftp, f => {
        
        (|| {
            if !is_dir {
                return f.rm(&remote);
            }
            let mut pending = vec![remote.clone()];
            let mut folders = Vec::new();
            while let Some(dir) = pending.pop() {
                for line in f.list(Some(&dir))? {
                    let Ok(item) = FtpFile::try_from(line.as_str()) else { continue };
                    let name = item.name();
                    if name == "." || name == ".." || name.is_empty() {
                        continue;
                    }
                    let child = format!("{}/{name}", dir.trim_end_matches('/'));
                    if item.is_directory() {
                        pending.push(child);
                    } else {
                        f.rm(&child)?;
                    }
                }
                folders.push(dir);
            }
            for dir in folders.iter().rev() {
                f.rmdir(dir)?;
            }
            Ok(())
        })()
    });
    res.map_err(|e| format!("FTP delete error: {e}"))?;
    release(p, ftp);
    Ok(())
}

/// Removes an empty folder via a single non-recursive `RMD`.
pub fn delete_empty_dir(p: &CloudProfile, rel_path: &str) -> Result<(), String> {
    let mut ftp = acquire(p)?;
    let remote = remote_full(p, rel_path);
    let res = on_conn!(&mut ftp, f => f.rmdir(&remote));
    res.map_err(|e| format!("FTP rmdir error: {e}"))?;
    release(p, ftp);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_parsing() {
        let t = parse_target("ftp://host.example");
        assert_eq!((t.addr.as_str(), t.host.as_str(), t.tls), ("host.example:21", "host.example", false));
        let t = parse_target("ftps://host.example:990/dir");
        assert_eq!((t.addr.as_str(), t.host.as_str(), t.tls), ("host.example:990", "host.example", true));
        let t = parse_target("10.0.0.5");
        assert_eq!((t.addr.as_str(), t.tls), ("10.0.0.5:21", false));
    }

    #[test]
    fn endpoint_and_path_edge_cases() {
        let t = parse_target("  FTPS://user:pass@Host.Example:2121/dir  ");
        assert_eq!((t.addr.as_str(), t.host.as_str(), t.tls), ("Host.Example:2121", "Host.Example", true));
        let t = parse_target("ftp://[::1]:2121/x");
        assert_eq!((t.addr.as_str(), t.host.as_str(), t.tls), ("[::1]:2121", "::1", false));
        let t = parse_target("ftp://[::1]/x");
        assert_eq!((t.addr.as_str(), t.host.as_str(), t.tls), ("[::1]:21", "::1", false));
        let t = parse_target("ftp://ali@ce@host.example/dir");
        assert_eq!((t.addr.as_str(), t.host.as_str()), ("host.example:21", "host.example"));
        let t = parse_target("");
        assert_eq!((t.addr.as_str(), t.host.as_str(), t.tls), (":21", "", false));

        let profile = |root: &str| CloudProfile {
            id: "f".into(),
            name: "f".into(),
            kind: crate::CloudKind::Ftp,
            endpoint: "ftp://host".into(),
            username: String::new(),
            secret: String::new(),
            root_path: root.into(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        };
        assert_eq!(remote_full(&profile(""), ""), "/");
        assert_eq!(remote_full(&profile("/"), "/"), "/");
        assert_eq!(remote_full(&profile("/"), "/a/"), "/a");
        assert_eq!(remote_full(&profile("/base/"), "/a/"), "/base/a");
        assert_eq!(remote_full(&profile("base"), ""), "/base");
        assert_eq!(join_rel("/a/", "b"), "a/b");
        assert_eq!(join_rel("", "b"), "b");

        for bad in ["", ".", "..", "a/b", "a\0b", "a\rb", "a\nb"] {
            assert!(bad_name(bad), "{bad:?}");
        }
        assert!(!bad_name("a\\b") && !bad_name("a b.txt") && !bad_name("файл.txt"));
        assert!(ftp_name_taken("file.txt", "FILE.TXT", None));
        assert!(!ftp_name_taken("file.txt", "File.TXT", Some("file.txt")));
        assert!(ftp_name_taken("file.txt", "file.txt", Some("file.txt")));
        assert!(!ftp_name_taken("a.txt", "b.txt", None));
    }

    #[test]
    fn list_collision_check_edges() {
        let lines = vec![
            "total 12".to_string(),
            String::new(),
            "-rw-r--r-- 1 owner group 5 Jul 21 08:12 file.txt".to_string(),
        ];
        assert!(ftp_list_check_taken(&lines, "FILE.TXT", None).unwrap());
        assert!(!ftp_list_check_taken(&lines, "File.TXT", Some("file.txt")).unwrap());
        assert!(!ftp_list_check_taken(&lines, "other.txt", None).unwrap());
        assert!(!ftp_list_check_taken(&["total 3".into()], "x", None).unwrap());
        // A line that cannot be parsed must fail closed, never look empty.
        assert!(ftp_list_check_taken(&["type=bogus; x".into()], "x", None).is_err());
    }
}
