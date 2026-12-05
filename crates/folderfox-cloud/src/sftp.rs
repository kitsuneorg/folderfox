//! SFTP backend (`russh` + `russh-sftp`, pure Rust, no OpenSSL / libssh2).
//!
//! Account fields: `endpoint` = `host`, `host:port` or `sftp://host:port`;
//! `username`; `secret` = password, or the passphrase of `key_file`;
//! `key_file` = private key path; `root_path` = start folder (empty = home).
//! Without a key file and password the ssh-agent and the default keys in
//! `~/.ssh` are tried. The host key is checked against `~/.ssh/known_hosts`:
//! an unknown host goes to the registered prompt (trust on first use), a
//! changed or revoked key is always refused.
//!
//! All calls block; they run on a private tokio runtime. Logged-in sessions
//! are kept for a short while and reused by the next call.

use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use russh::client;
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::OpenFlags;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::known_hosts::{self, HostKeyState};
use crate::{CANCELLED, CloudProfile, Progress, RemoteEntry};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Whole handshake incl. the host-key question; must outlast the 120 s the
/// prompt waits for the user (`cloud_vfs::init_sftp`).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(150);
const IO_TIMEOUT: Duration = Duration::from_secs(60);
const POOL_TTL: Duration = Duration::from_secs(60);
const POOL_MAX: usize = 6;
const CHUNK: usize = 128 * 1024;

// ------------------------------------------------------------- host / URI

/// `(host, port)` of an endpoint text; the port defaults to 22.
pub fn parse_endpoint(endpoint: &str) -> (String, u16) {
    let e = endpoint.trim();
    let e = e.strip_prefix("sftp://").or_else(|| e.strip_prefix("ssh://")).unwrap_or(e);
    let hostport = e.split('/').next().unwrap_or("");
    let hostport = hostport.rsplit('@').next().unwrap_or(hostport);
    if let Some(rest) = hostport.strip_prefix('[') {
        // [v6]:port
        let (h, tail) = rest.split_once(']').unwrap_or((rest, ""));
        let port = tail.strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(22);
        return (h.to_string(), port);
    }
    match hostport.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') && p.parse::<u16>().is_ok() => (h.to_string(), p.parse().unwrap_or(22)),
        _ => (hostport.to_string(), 22),
    }
}

/// A parsed `sftp://user[:password]@host[:port]/path` address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpUri {
    pub user: String,
    pub password: String,
    pub host: String,
    pub port: u16,
    /// Path on the server without the leading slash (empty = start folder).
    pub path: String,
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len() + 0
            && let (Some(h), Some(l)) = ((b[i + 1] as char).to_digit(16), (b[i + 2] as char).to_digit(16))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses `sftp://[user[:password]@]host[:port][/path]`; `None` for other text.
pub fn parse_uri(uri: &str) -> Option<SftpUri> {
    let rest = uri.trim().strip_prefix("sftp://").or_else(|| uri.trim().strip_prefix("SFTP://"))?;
    let (auth_host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (userinfo, hostport) = match auth_host.rsplit_once('@') {
        Some((u, h)) => (u, h),
        None => ("", auth_host),
    };
    if hostport.is_empty() {
        return None;
    }
    let (user, password) = match userinfo.split_once(':') {
        Some((u, p)) => (pct_decode(u), pct_decode(p)),
        None => (pct_decode(userinfo), String::new()),
    };
    let (host, port) = parse_endpoint(hostport);
    if host.is_empty() {
        return None;
    }
    Some(SftpUri { user, password, host, port, path: pct_decode(path).trim_matches('/').to_string() })
}

/// Remote path of `rel` under the account's start folder.
pub fn remote_path(p: &CloudProfile, rel: &str) -> String {
    let root = p.root_path.trim();
    let base = match root.trim_end_matches('/') {
        "" if root.starts_with('/') => String::new(),
        "" | "~" | "." => ".".to_string(),
        r => r.to_string(),
    };
    let rel = rel.trim_matches('/');
    match (base.is_empty(), rel.is_empty()) {
        (true, true) => "/".into(),
        (true, false) => format!("/{rel}"),
        (false, true) => base,
        (false, false) => format!("{base}/{rel}"),
    }
}

// ------------------------------------------------------- host key prompt

/// What the user is asked about an unknown server.
#[derive(Clone, Debug)]
pub struct HostKeyQuery {
    pub host: String,
    pub port: u16,
    pub key_type: String,
    /// `SHA256:...`
    pub fingerprint: String,
}

type Prompt = Box<dyn Fn(&HostKeyQuery) -> bool + Send + Sync>;
static PROMPT: OnceLock<Prompt> = OnceLock::new();

/// Registers the trust-on-first-use question (may block until the user
/// answers; `true` = trust and remember). Without one, unknown hosts are
/// refused.
pub fn set_host_key_prompt(f: impl Fn(&HostKeyQuery) -> bool + Send + Sync + 'static) {
    let _ = PROMPT.set(Box::new(f));
}

struct Handler {
    host: String,
    port: u16,
    /// Why the key was refused, for the error text.
    refusal: Arc<Mutex<Option<String>>>,
}

impl Handler {
    fn refuse(&self, why: String) {
        *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
    }
}

impl client::Handler for Handler {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let key = key.public_key();
        let Ok(line) = key.to_openssh() else { return Ok(false) };
        let mut f = line.split_whitespace();
        let (Some(kt), Some(b64)) = (f.next(), f.next()) else { return Ok(false) };
        let (kt, b64) = (kt.to_string(), b64.to_string());
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let path = known_hosts::default_path();
        let text = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        match known_hosts::check(&text, &self.host, self.port, &kt, &b64) {
            HostKeyState::Known => Ok(true),
            HostKeyState::Changed { line } => {
                self.refuse(format!(
                    "SFTP: ключ сервера {} изменился (known_hosts, строка {line}); отпечаток {fingerprint}. Подключение отклонено: возможна подмена сервера. Если ключ сменили намеренно, удалите старую строку из known_hosts",
                    self.host
                ));
                Ok(false)
            }
            HostKeyState::Revoked { line } => {
                self.refuse(format!("SFTP: ключ сервера {} отозван (known_hosts, строка {line})", self.host));
                Ok(false)
            }
            HostKeyState::Unknown => {
                let q = HostKeyQuery { host: self.host.clone(), port: self.port, key_type: kt.clone(), fingerprint };
                let asked = tokio::task::spawn_blocking(move || PROMPT.get().is_some_and(|ask| ask(&q))).await.unwrap_or(false);
                if !asked {
                    self.refuse(format!("SFTP: ключ сервера {} не подтверждён", self.host));
                    return Ok(false);
                }
                if let Some(p) = path {
                    // Trusted for this connection even if it cannot be saved.
                    let _ = known_hosts::append(&p, &self.host, self.port, &kt, &b64);
                }
                Ok(true)
            }
        }
    }
}

// ----------------------------------------------------------- connections

fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("folderfox-sftp")
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

struct Conn {
    handle: client::Handle<Handler>,
    sftp: Arc<SftpSession>,
}

static POOL: Mutex<Vec<(String, Instant, Conn)>> = Mutex::new(Vec::new());

fn pool_key(p: &CloudProfile) -> String {
    format!("{}\0{}\0{}\0{}\0{}", p.endpoint, p.username, p.secret, p.key_file, p.root_path)
}

fn default_keys() -> Vec<std::path::PathBuf> {
    let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) else { return Vec::new() };
    let ssh = std::path::PathBuf::from(home).join(".ssh");
    ["id_ed25519", "id_ecdsa", "id_rsa"].iter().map(|n| ssh.join(n)).filter(|p| p.is_file()).collect()
}

async fn auth_key(h: &mut client::Handle<Handler>, user: &str, key: PrivateKey) -> Result<bool, String> {
    let hash = h.best_supported_rsa_hash().await.map_err(|e| e.to_string())?.flatten();
    let res = h
        .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
        .await
        .map_err(|e| e.to_string())?;
    Ok(res.success())
}

/// Offers the identities of an agent one by one; true on the first accepted.
async fn offer_identities<S>(h: &mut client::Handle<Handler>, user: &str, agent: &mut russh::keys::agent::client::AgentClient<S>) -> bool
where
    S: russh::keys::agent::client::AgentStream + Unpin + Send + 'static,
{
    use russh::keys::agent::AgentIdentity;
    let Ok(ids) = agent.request_identities().await else { return false };
    for id in ids {
        let AgentIdentity::PublicKey { key, .. } = id else { continue };
        let hash = h.best_supported_rsa_hash().await.ok().flatten().flatten();
        if let Ok(r) = h.authenticate_publickey_with(user, key, hash, agent).await
            && r.success()
        {
            return true;
        }
    }
    false
}

/// Tries the identities of the ssh-agent (Unix socket, Windows OpenSSH pipe,
/// Pageant). Quietly `false` when there is no agent.
async fn auth_agent(h: &mut client::Handle<Handler>, user: &str) -> bool {
    use russh::keys::agent::client::AgentClient;
    #[cfg(unix)]
    {
        match AgentClient::connect_env().await {
            Ok(mut a) => offer_identities(h, user, &mut a).await,
            Err(_) => false,
        }
    }
    #[cfg(windows)]
    {
        if let Ok(mut a) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await
            && offer_identities(h, user, &mut a).await
        {
            return true;
        }
        match AgentClient::connect_pageant().await {
            Ok(mut a) => offer_identities(h, user, &mut a).await,
            Err(_) => false,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (h, user);
        false
    }
}

/// The host-key algorithms to offer when `types` (names from known_hosts) are
/// recorded for the host: only those, in our default order. `None` keeps the
/// defaults (nothing recorded, or nothing we can map).
fn preferred_algorithms(types: &[String]) -> Option<Vec<russh::keys::Algorithm>> {
    let rsa = types.iter().any(|t| t == "ssh-rsa");
    let keys: Vec<_> = russh::Preferred::DEFAULT
        .key
        .iter()
        .filter(|a| {
            let n = a.to_string();
            types.contains(&n) || (rsa && n.starts_with("rsa-sha2-"))
        })
        .cloned()
        .collect();
    (!keys.is_empty()).then_some(keys)
}

async fn open(p: &CloudProfile) -> Result<Conn, String> {
    let (host, port) = parse_endpoint(&p.endpoint);
    if host.is_empty() {
        return Err("SFTP: не указан сервер".into());
    }
    let user = if p.username.is_empty() {
        std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default()
    } else {
        p.username.clone()
    };
    let refusal = Arc::new(Mutex::new(None));
    let handler = Handler { host: host.clone(), port, refusal: refusal.clone() };
    // Key types already recorded for the host go first (as OpenSSH does), so
    // a server with several host keys presents one we can compare.
    let known = known_hosts::default_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let mut preferred = russh::Preferred::DEFAULT;
    if let Some(keys) = preferred_algorithms(&known_hosts::recorded_types(&known, &host, port)) {
        preferred.key = std::borrow::Cow::Owned(keys);
    }
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        preferred,
        ..Default::default()
    });
    // The 20 s limit covers the TCP connect only: the trust prompt inside the
    // handshake can legitimately wait much longer.
    let stream = match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect((host.as_str(), port))).await {
        Err(_) => return Err(format!("SFTP: {host}:{port}: время ожидания подключения истекло")),
        Ok(Err(e)) => return Err(format!("SFTP connect {host}:{port}: {e}")),
        Ok(Ok(s)) => s,
    };
    let _ = stream.set_nodelay(true);
    let connected = tokio::time::timeout(HANDSHAKE_TIMEOUT, client::connect_stream(config, stream, handler)).await;
    let mut h = match connected {
        Err(_) => return Err(format!("SFTP: {host}:{port}: время ожидания подключения истекло")),
        Ok(Err(e)) => {
            let why = refusal.lock().unwrap_or_else(|e| e.into_inner()).clone();
            return Err(why.unwrap_or_else(|| format!("SFTP connect {host}:{port}: {e}")));
        }
        Ok(Ok(h)) => h,
    };
    let login = async {
        let pass = (!p.secret.is_empty()).then_some(p.secret.as_str());
        if !p.key_file.is_empty() {
            let key = russh::keys::load_secret_key(&p.key_file, pass).map_err(|e| format!("SFTP: ключ {}: {e}", p.key_file))?;
            return auth_key(&mut h, &user, key).await;
        }
        if let Some(pw) = pass
            && h.authenticate_password(user.as_str(), pw).await.map_err(|e| e.to_string())?.success()
        {
            return Ok(true);
        }
        if auth_agent(&mut h, &user).await {
            return Ok(true);
        }
        for k in default_keys() {
            // A key that needs a passphrase we do not have is skipped.
            if let Ok(key) = russh::keys::load_secret_key(&k, pass)
                && auth_key(&mut h, &user, key).await?
            {
                return Ok(true);
            }
        }
        Ok::<bool, String>(false)
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, login).await {
        Err(_) => return Err("SFTP: время ожидания входа истекло".into()),
        Ok(Err(e)) => return Err(e),
        Ok(Ok(false)) => return Err(format!("SFTP: вход на {host} отклонён (проверьте логин, пароль или ключ)")),
        Ok(Ok(true)) => {}
    }
    let chan = h.channel_open_session().await.map_err(|e| format!("SFTP: {e}"))?;
    chan.request_subsystem(true, "sftp").await.map_err(|e| format!("SFTP: {e}"))?;
    let sftp = SftpSession::new(chan.into_stream()).await.map_err(|e| format!("SFTP: {e}"))?;
    sftp.set_timeout(IO_TIMEOUT.as_secs());
    Ok(Conn { handle: h, sftp: Arc::new(sftp) })
}

async fn acquire(p: &CloudProfile) -> Result<Conn, String> {
    let key = pool_key(p);
    let taken = {
        let mut g = POOL.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|(_, at, c)| at.elapsed() < POOL_TTL && !c.handle.is_closed());
        g.iter().position(|(k, _, _)| *k == key).map(|i| g.remove(i))
    };
    match taken {
        Some((_, _, c)) => Ok(c),
        None => open(p).await,
    }
}

fn release(p: &CloudProfile, c: Conn) {
    let mut g = POOL.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= POOL_MAX {
        g.remove(0);
    }
    g.push((pool_key(p), Instant::now(), c));
}

/// Runs `f` on a logged-in session; a session that failed is dropped, a
/// healthy one goes back to the pool.
fn run<T, Fut>(p: &CloudProfile, f: impl FnOnce(Arc<SftpSession>) -> Fut) -> Result<T, String>
where
    Fut: Future<Output = Result<T, String>>,
{
    rt().block_on(async {
        let conn = acquire(p).await?;
        let res = f(conn.sftp.clone()).await;
        if res.is_ok() {
            release(p, conn);
        }
        res
    })
}

fn err(what: &str, e: impl std::fmt::Display) -> String {
    format!("SFTP {what}: {e}")
}

// ------------------------------------------------------------- operations

pub fn list(p: &CloudProfile, rel_path: &str) -> Result<Vec<RemoteEntry>, String> {
    let dir = remote_path(p, rel_path);
    let prefix = rel_path.trim_matches('/').to_string();
    run(p, |s| async move {
        let items = s.read_dir(dir.as_str()).await.map_err(|e| err("LIST", e))?;
        let mut out = Vec::new();
        for it in items {
            let name = it.file_name().to_string();
            if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
                continue;
            }
            let mut meta = it.metadata();
            let mut is_dir = it.file_type().is_dir();
            if it.file_type().is_symlink() {
                // Show a link as what it points at; a dangling one as a file.
                if let Ok(m) = s.metadata(it.path()).await {
                    is_dir = m.is_dir();
                    meta = m;
                }
            }
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .filter(|&t| t > 0);
            out.push(RemoteEntry {
                rel_path: if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") },
                name,
                is_dir,
                size: if is_dir { 0 } else { meta.len() },
                modified_unix: modified,
                remote_id: None,
                thumbnail_url: None,
                parent_id: None,
            });
        }
        Ok(out)
    })
}

/// Awaits `fut` for at most [`IO_TIMEOUT`].
async fn timed<T>(fut: impl Future<Output = std::io::Result<T>>, what: &str) -> Result<T, String> {
    match tokio::time::timeout(IO_TIMEOUT, fut).await {
        Err(_) => Err(format!("SFTP {what}: время ожидания истекло")),
        Ok(r) => r.map_err(|e| err(what, e)),
    }
}

pub fn download(p: &CloudProfile, rel_path: &str, dest: &Path, progress: &dyn Progress) -> Result<(), String> {
    let remote = remote_path(p, rel_path);
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut out = std::fs::File::create(dest).map_err(|e| e.to_string())?;
    let res = run(p, |s| async move {
        let mut f = s.open(remote.as_str()).await.map_err(|e| err("RETR", e))?;
        let mut buf = vec![0u8; CHUNK];
        loop {
            if progress.cancelled() {
                return Err(CANCELLED.into());
            }
            let n = timed(f.read(&mut buf), "RETR").await?;
            if n == 0 {
                return Ok(());
            }
            std::io::Write::write_all(&mut out, &buf[..n]).map_err(|e| e.to_string())?;
            progress.bytes(n as u64);
        }
    });
    if res.is_err() {
        // Never leave a truncated file behind.
        let _ = std::fs::remove_file(dest);
    }
    res
}

fn join_rel(dir: &str, name: &str) -> String {
    let dir = dir.trim_matches('/');
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

fn bad_name(name: &str) -> bool {
    name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0'])
}

/// Uploads under a temporary name and renames it into place, so a failed or
/// cancelled upload never damages an existing file.
pub fn put(p: &CloudProfile, src: &Path, remote_dir: &str, name: &str, overwrite: bool, progress: &dyn Progress) -> Result<(), String> {
    if bad_name(name) {
        return Err(format!("SFTP: недопустимое имя: {}", name.escape_debug()));
    }
    let target = remote_path(p, &join_rel(remote_dir, name));
    let temp = remote_path(p, &join_rel(remote_dir, &format!(".folderfox-{}-{}.part", std::process::id(), crate::next_seq())));
    let mut file = std::fs::File::open(src).map_err(|e| e.to_string())?;
    let res = run(p, |s| async move {
        let mut out = s
            .open_with_flags(temp.as_str(), OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE)
            .await
            .map_err(|e| err("STOR", e))?;
        let mut buf = vec![0u8; CHUNK];
        let sent: Result<(), String> = async {
            loop {
                if progress.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                let n = std::io::Read::read(&mut file, &mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                timed(out.write_all(&buf[..n]), "STOR").await?;
                progress.bytes(n as u64);
            }
            timed(out.shutdown(), "STOR").await
        }
        .await;
        if let Err(e) = sent {
            let _ = s.remove_file(temp.as_str()).await;
            return Err(e);
        }
        let moved: Result<(), String> = async {
            if overwrite {
                // Atomic replace where the server can, else delete + rename.
                if s.posix_rename(temp.as_str(), target.as_str()).await.map_err(|e| err("rename", e))? {
                    return Ok(());
                }
                // No atomic replace: park the old file under a backup name, so
                // a failure can put it back (the data is never deleted first).
                if s.try_exists(target.as_str()).await.unwrap_or(false) {
                    let backup = format!("{temp}.bak");
                    s.rename(target.as_str(), backup.as_str()).await.map_err(|e| err("rename", e))?;
                    return match s.rename(temp.as_str(), target.as_str()).await {
                        Ok(()) => {
                            let _ = s.remove_file(backup.as_str()).await;
                            Ok(())
                        }
                        Err(e) => {
                            let _ = s.rename(backup.as_str(), target.as_str()).await;
                            Err(err("rename", e))
                        }
                    };
                }
            }
            s.rename(temp.as_str(), target.as_str()).await.map_err(|e| err("rename", e))
        }
        .await;
        if moved.is_err() {
            let _ = s.remove_file(temp.as_str()).await;
        }
        moved
    });
    if res.is_err() && progress.cancelled() {
        return Err(CANCELLED.into());
    }
    res
}

pub fn mkdir(p: &CloudProfile, parent_rel: &str, name: &str) -> Result<(), String> {
    if bad_name(name) {
        return Err(format!("SFTP: недопустимое имя: {}", name.escape_debug()));
    }
    let path = remote_path(p, &join_rel(parent_rel, name));
    run(p, |s| async move { s.create_dir(path.as_str()).await.map_err(|e| err("MKDIR", e)) })
}

pub fn rename(p: &CloudProfile, rel_path: &str, new_name: &str) -> Result<(), String> {
    move_to(p, rel_path, crate::split_rel(rel_path).0, new_name)
}

/// Renames or moves on the server; an existing target is an error (never
/// replaced).
pub fn move_to(p: &CloudProfile, rel_path: &str, dest_dir: &str, new_name: &str) -> Result<(), String> {
    if bad_name(new_name) {
        return Err(format!("SFTP: недопустимое имя: {}", new_name.escape_debug()));
    }
    let (from, to) = (remote_path(p, rel_path), remote_path(p, &join_rel(dest_dir, new_name)));
    let name = new_name.to_string();
    run(p, |s| async move {
        if s.try_exists(to.as_str()).await.map_err(|e| err("rename", e))? {
            return Err(format!("SFTP: «{name}» уже существует"));
        }
        s.rename(from.as_str(), to.as_str()).await.map_err(|e| err("rename", e))
    })
}

/// Deletes a file or link, or a folder with everything inside (links are
/// removed, never followed).
pub fn delete(p: &CloudProfile, rel_path: &str, is_dir: bool) -> Result<(), String> {
    let root = remote_path(p, rel_path);
    run(p, |s| async move {
        if !is_dir {
            return s.remove_file(root.as_str()).await.map_err(|e| err("DELETE", e));
        }
        // A link (even one that points at a folder) is removed itself; its
        // target is never entered.
        if s.symlink_metadata(root.as_str()).await.is_ok_and(|m| m.is_symlink()) {
            return s.remove_file(root.as_str()).await.map_err(|e| err("DELETE", e));
        }
        let mut pending = vec![root.clone()];
        let mut folders = Vec::new();
        while let Some(dir) = pending.pop() {
            for it in s.read_dir(dir.as_str()).await.map_err(|e| err("DELETE", e))? {
                let child = format!("{}/{}", dir.trim_end_matches('/'), it.file_name());
                // `file_type` comes from the entry itself (lstat semantics), so a
                // link to a folder is a link here and gets removed, not entered.
                if it.file_type().is_dir() && !it.file_type().is_symlink() {
                    pending.push(child);
                } else {
                    s.remove_file(child.as_str()).await.map_err(|e| err("DELETE", e))?;
                }
            }
            folders.push(dir);
        }
        for d in folders.iter().rev() {
            s.remove_dir(d.as_str()).await.map_err(|e| err("DELETE", e))?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CloudKind;

    fn prof(root: &str) -> CloudProfile {
        CloudProfile {
            id: "s".into(),
            name: "s".into(),
            kind: CloudKind::Sftp,
            endpoint: "h".into(),
            username: String::new(),
            secret: String::new(),
            root_path: root.into(),
            insecure_tls: false,
            key_file: String::new(),
        }
    }

    #[test]
    fn endpoints() {
        assert_eq!(parse_endpoint("host.example"), ("host.example".into(), 22));
        assert_eq!(parse_endpoint("host.example:2222"), ("host.example".into(), 2222));
        assert_eq!(parse_endpoint("sftp://u@host:2200/dir"), ("host".into(), 2200));
        assert_eq!(parse_endpoint("[::1]:2022"), ("::1".into(), 2022));
        assert_eq!(parse_endpoint("[::1]"), ("::1".into(), 22));
    }

    #[test]
    fn uris() {
        let u = parse_uri("sftp://bob@host.example:2222/srv/data/").unwrap();
        assert_eq!((u.user.as_str(), u.host.as_str(), u.port, u.path.as_str()), ("bob", "host.example", 2222, "srv/data"));
        assert!(u.password.is_empty());
        let u = parse_uri("sftp://al%40x:p%3Aw@h/a%20b").unwrap();
        assert_eq!((u.user.as_str(), u.password.as_str(), u.port, u.path.as_str()), ("al@x", "p:w", 22, "a b"));
        let u = parse_uri("sftp://alias").unwrap();
        assert_eq!((u.user.as_str(), u.host.as_str(), u.path.as_str()), ("", "alias", ""));
        assert!(parse_uri("ftp://h/x").is_none());
        assert!(parse_uri("sftp://").is_none());
        assert!(parse_uri("sftp://u@/x").is_none());
    }

    #[test]
    fn remote_paths() {
        assert_eq!(remote_path(&prof(""), ""), ".");
        assert_eq!(remote_path(&prof(""), "a/b"), "./a/b");
        assert_eq!(remote_path(&prof("~"), "a"), "./a");
        assert_eq!(remote_path(&prof("/srv/x/"), "a"), "/srv/x/a");
        assert_eq!(remote_path(&prof("/"), ""), "/");
        assert_eq!(remote_path(&prof("/"), "etc"), "/etc");
    }

    #[test]
    fn recorded_key_types_steer_the_offer() {
        let names = |t: &[&str]| {
            let t: Vec<String> = t.iter().map(|s| s.to_string()).collect();
            preferred_algorithms(&t).map(|v| v.iter().map(|a| a.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(names(&["ssh-ed25519"]).unwrap(), ["ssh-ed25519"]);
        assert_eq!(names(&["ssh-rsa", "ssh-ed25519"]).unwrap(), ["ssh-ed25519", "rsa-sha2-512", "rsa-sha2-256", "ssh-rsa"]);
        assert!(names(&[]).is_none() && names(&["sk-ssh-ed25519@openssh.com"]).is_none());
    }

    #[test]
    fn names() {
        assert!(bad_name("a/b") && bad_name("..") && bad_name(""));
        assert!(!bad_name("a b.txt"));
    }
}
