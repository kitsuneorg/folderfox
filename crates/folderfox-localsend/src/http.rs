//! Lightweight HTTP/1.1 + rustls server & client for LocalSend Protocol v2.
//! Zero heavy async runtime overhead: handles concurrent connections cleanly on
//! OS threads with bounded streaming buffers (256 KiB).

use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead as _, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const MAX_ACTIVE_CONNS: usize = 32;
const MAX_REQ_LINE_BYTES: u64 = 8192;
const MAX_COLLECT_DEPTH: usize = 64;

struct ConnGuard(Arc<AtomicUsize>);
impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::{ClientConnection, ServerConnection, StreamOwned};

use crate::proto::{
    DeviceInfo, FileMeta, Peer, PrepareUploadReq, PrepareUploadResp, guess_mime, safe_dest_rel,
};
use crate::session::{ActiveSession, CopyError, Limits, OfferError, PinGuard, SessionStore, check_offer, copy_limited, has_room};
use crate::tls::{Identity, client_config};

#[derive(Clone, Debug)]
pub struct IncomingOffer {
    pub session_id: String,
    pub sender: DeviceInfo,
    pub files: Vec<FileMeta>,
}

#[derive(Clone, Debug)]
pub struct TransferProgress {
    pub file_name: String,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub done_files: usize,
    pub total_files: usize,
}

/// Callback invoked when a peer wants to send files: return `Some(dest_dir)` to
/// accept into that directory, or `None` to reject (`403`).
pub type OfferHandler = Arc<dyn Fn(IncomingOffer) -> Option<PathBuf> + Send + Sync>;
pub type ProgressHandler = Arc<dyn Fn(TransferProgress) + Send + Sync>;

struct ServerState {
    me: DeviceInfo,
    pin: Mutex<Option<String>>,
    on_offer: OfferHandler,
    on_progress: Option<ProgressHandler>,
    peers: Arc<Mutex<HashMap<String, Peer>>>,
    sessions: SessionStore,
    limits: Limits,
    pin_guard: PinGuard,
    seq: AtomicU64,
}

/// Starts the LocalSend HTTPS server on `port` (or falls back to an OS-assigned port).
#[allow(clippy::too_many_arguments)]
pub fn start_server(
    mut me: DeviceInfo,
    identity: Identity,
    pin: Option<String>,
    peers: Arc<Mutex<HashMap<String, Peer>>>,
    on_offer: OfferHandler,
    on_progress: Option<ProgressHandler>,
    limits: Limits,
    stop: Arc<AtomicBool>,
) -> Result<(u16, std::thread::JoinHandle<()>), String> {
    let listener = TcpListener::bind(("0.0.0.0", me.port))
        .or_else(|_| TcpListener::bind(("0.0.0.0", 0)))
        .map_err(|e| format!("LocalSend bind failed: {e}"))?;
    let actual_port = listener.local_addr().map_err(|e| e.to_string())?.port();
    me.port = actual_port;
    let _ = listener.set_nonblocking(true);

    let state = Arc::new(ServerState {
        me,
        pin: Mutex::new(pin),
        on_offer,
        on_progress,
        peers,
        sessions: SessionStore::default(),
        limits,
        pin_guard: PinGuard::default(),
        seq: AtomicU64::new(1),
    });
    let active_conns = Arc::new(AtomicUsize::new(0));

    let handle = std::thread::Builder::new()
        .name("folderfox-localsend-http".into())
        .spawn(move || {
            let mut last_sweep = Instant::now();
            while !stop.load(Ordering::Relaxed) {
                if last_sweep.elapsed() >= Duration::from_secs(15) {
                    last_sweep = Instant::now();
                    state.sessions.expire(Instant::now(), state.limits.session_idle);
                }
                match listener.accept() {
                    Ok((stream, addr)) => {
                        if active_conns.fetch_add(1, Ordering::AcqRel) >= MAX_ACTIVE_CONNS {
                            active_conns.fetch_sub(1, Ordering::AcqRel);
                            drop(stream);
                            continue;
                        }
                        let guard = ConnGuard(active_conns.clone());
                        let st = state.clone();
                        let tls_cfg = identity.server_config.clone();
                        if std::thread::Builder::new()
                            .name("localsend-conn".into())
                            .spawn(move || {
                                let _guard = guard;
                                let _ = stream.set_nonblocking(false);
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                                let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                                if let Ok(conn) = ServerConnection::new(tls_cfg) {
                                    let tls = StreamOwned::new(conn, stream);
                                    let _ = handle_connection(tls, addr, &st);
                                }
                            })
                            .is_err()
                        {
                            // guard dropped automatically on spawn error
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        })
        .map_err(|e| e.to_string())?;

    Ok((actual_port, handle))
}

fn handle_connection<S: Read + Write>(
    stream: S,
    peer_addr: SocketAddr,
    st: &ServerState,
) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut req_line = String::new();
    if reader.by_ref().take(MAX_REQ_LINE_BYTES).read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    if req_line.len() as u64 >= MAX_REQ_LINE_BYTES && !req_line.ends_with('\n') {
        return write_response(reader.get_mut(), 414, "URI Too Long", b"");
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();

    st.sessions.expire(Instant::now(), st.limits.session_idle);

    let mut content_len_hdr: Option<u64> = None;
    for _ in 0..100 {
        let mut line = String::new();
        if reader.by_ref().take(8192).read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_len_hdr = v.trim().parse().ok();
        }
    }
    let content_len = content_len_hdr.unwrap_or(0) as usize;

    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let qparams = parse_query(query);

    match (method.as_str(), path) {
        ("GET", "/api/localsend/v2/info") => {
            let body = serde_json::to_vec(&st.me).unwrap_or_default();
            write_response(reader.get_mut(), 200, "OK", &body)
        }
        ("POST", "/api/localsend/v2/register") => {
            let body = read_exact_bounded(&mut reader, content_len, 64 * 1024)?;
            if let Ok(info) = serde_json::from_slice::<DeviceInfo>(&body)
                && info.fingerprint != st.me.fingerprint
                && let Ok(mut map) = st.peers.lock()
                && let crate::discovery::PeerUpdate::Rejected(why) =
                    crate::discovery::upsert_peer(&mut map, peer_addr.ip(), info, crate::discovery::now_unix())
            {
                eprintln!("localsend: ignored conflicting register from {} ({why})", peer_addr.ip());
            }
            let resp = serde_json::to_vec(&st.me).unwrap_or_default();
            write_response(reader.get_mut(), 200, "OK", &resp)
        }
        ("POST", "/api/localsend/v2/prepare-upload") => {
            let now = Instant::now();
            if st.pin_guard.blocked(peer_addr.ip(), now) {
                return write_response(reader.get_mut(), 429, "Too Many Requests", b"{\"message\":\"Too many attempts\"}");
            }
            if let Some(req_pin) = st.pin.lock().unwrap_or_else(|e| e.into_inner()).as_deref()
                && !req_pin.is_empty()
            {
                match qparams.get("pin") {
                    Some(given) if given == req_pin => st.pin_guard.record_ok(peer_addr.ip()),
                    Some(_) => {
                        st.pin_guard.record_fail(peer_addr.ip(), now);
                        return write_response(reader.get_mut(), 401, "Unauthorized", b"{\"message\":\"PIN required\"}");
                    }
                    None => {
                        return write_response(reader.get_mut(), 401, "Unauthorized", b"{\"message\":\"PIN required\"}");
                    }
                }
            }
            let body = read_exact_bounded(&mut reader, content_len, 4 * 1024 * 1024)?;
            let Ok(req) = serde_json::from_slice::<PrepareUploadReq>(&body) else {
                return write_response(reader.get_mut(), 400, "Bad Request", b"{}");
            };
            let total = match check_offer(req.files.values(), &st.limits) {
                Ok(t) => t,
                Err(OfferError::TooLarge) => {
                    return write_response(reader.get_mut(), 413, "Payload Too Large", b"{\"message\":\"Too large\"}");
                }
                Err(_) => return write_response(reader.get_mut(), 400, "Bad Request", b"{}"),
            };
            if st.sessions.len() >= st.limits.max_sessions {
                return write_response(reader.get_mut(), 429, "Too Many Requests", b"{\"message\":\"Busy\"}");
            }
            let seq = st.seq.fetch_add(1, Ordering::Relaxed);
            let session_id = format!("folderfox-{}{}", crate::tls::random_pin(9), crate::tls::random_pin(9));
            let offer = IncomingOffer {
                session_id: session_id.clone(),
                sender: req.info,
                files: req.files.values().cloned().collect(),
            };
            let Some(dest_dir) = (st.on_offer)(offer) else {
                return write_response(reader.get_mut(), 403, "Forbidden", b"{\"message\":\"Rejected\"}");
            };
            if !has_room(&st.limits, &dest_dir, total) {
                return write_response(reader.get_mut(), 507, "Insufficient Storage", b"{\"message\":\"No space\"}");
            }
            let mut file_tokens = BTreeMap::new();
            let mut session_files = HashMap::new();
            for (idx, (id, meta)) in req.files.into_iter().enumerate() {
                let tok = format!("tok-{seq}-{idx}-{}", crate::tls::random_pin(9));
                file_tokens.insert(id.clone(), tok.clone());
                session_files.insert(id, (meta, tok));
            }
            st.sessions.insert(
                session_id.clone(),
                Arc::new(ActiveSession::new(dest_dir, session_files, Instant::now())),
            );
            let resp = serde_json::to_vec(&PrepareUploadResp {
                session_id,
                files: file_tokens,
            })
            .unwrap_or_default();
            write_response(reader.get_mut(), 200, "OK", &resp)
        }
        ("POST", "/api/localsend/v2/upload") => {
            let sid = qparams.get("sessionId").cloned().unwrap_or_default();
            let fid = qparams.get("fileId").cloned().unwrap_or_default();
            let tok = qparams.get("token").cloned().unwrap_or_default();
            let Some(session) = st.sessions.get(&sid) else {
                return write_response(reader.get_mut(), 403, "Forbidden", b"{}");
            };
            let Some((meta, expected_tok)) = session.files.get(&fid) else {
                return write_response(reader.get_mut(), 400, "Bad Request", b"{}");
            };
            if *expected_tok != tok || session.cancelled.load(Ordering::Relaxed) {
                return write_response(reader.get_mut(), 403, "Forbidden", b"{}");
            }
            if session.is_done(&fid) {
                return write_response(reader.get_mut(), 409, "Conflict", b"{}");
            }
            let Some(len) = content_len_hdr else {
                return write_response(reader.get_mut(), 411, "Length Required", b"{}");
            };
            if len > meta.size {
                return write_response(reader.get_mut(), 413, "Payload Too Large", b"{}");
            }
            if len != meta.size {
                return write_response(reader.get_mut(), 400, "Bad Request", b"{}");
            }
            let Some(rel) = safe_dest_rel(&meta.file_name) else {
                return write_response(reader.get_mut(), 400, "Bad Request", b"{}");
            };
            let base_target = session.dest_dir.join(&rel);
            if let Some(p) = base_target.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            // Atomically claim a brand-new .part file before registering it or entering
            // cleanup so a name collision can never delete someone else's file.
            let Ok((part, mut f)) = create_unique_part(&base_target, &st.seq) else {
                return write_response(reader.get_mut(), 500, "Internal Server Error", b"");
            };
            session.register_partial(part.clone());
            let res = (|| -> Result<(), CopyError> {
                let written = copy_limited(&mut reader, &mut f, len, meta.size, |done| {
                    session.touch();
                    if let Some(cb) = &st.on_progress {
                        cb(TransferProgress {
                            file_name: meta.file_name.clone(),
                            done_bytes: done,
                            total_bytes: len,
                            done_files: 0,
                            total_files: session.files.len(),
                        });
                    }
                    !session.cancelled.load(Ordering::Relaxed)
                })?;
                if written != meta.size {
                    return Err(CopyError::Incomplete);
                }
                f.flush().map_err(CopyError::Io)?;
                drop(f);
                // Atomically place into a free name without clobbering existing files or symlinks.
                for _ in 0..64 {
                    let target = unique_target(&base_target);
                    match folderfox_core::fsmove::rename_no_replace(&part, &target) {
                        Ok(()) => return Ok(()),
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                        Err(e) => return Err(CopyError::Io(e)),
                    }
                }
                Err(CopyError::Io(io::Error::new(io::ErrorKind::AlreadyExists, "target name exhausted")))
            })();
            match res {
                Ok(()) => {
                    session.forget_partial(&part);
                    session.mark_done(&fid);
                    if session.all_done() {
                        st.sessions.finish(&sid);
                    }
                    write_response(reader.get_mut(), 200, "OK", b"")
                }
                Err(e) => {
                    session.forget_partial(&part);
                    let _ = std::fs::remove_file(&part);
                    match e {
                        CopyError::TooLarge => write_response(reader.get_mut(), 413, "Payload Too Large", b""),
                        _ => write_response(reader.get_mut(), 500, "Internal Server Error", b""),
                    }
                }
            }
        }
        ("POST", "/api/localsend/v2/cancel") => {
            if let Some(sid) = qparams.get("sessionId") {
                st.sessions.cancel(sid);
            }
            write_response(reader.get_mut(), 200, "OK", b"")
        }
        _ => write_response(reader.get_mut(), 404, "Not Found", b""),
    }
}

/// Sends a list of local files to a discovered LocalSend peer.
pub fn send_files(
    me: &DeviceInfo,
    identity: &Identity,
    peer: &Peer,
    files: &[PathBuf],
    pin: Option<&str>,
    cancel: &AtomicBool,
    on_progress: impl Fn(TransferProgress),
) -> Result<(), String> {
    if peer.info.protocol.eq_ignore_ascii_case("http") && !peer.explicit {
        return Err("Получатель использует незащищённый http; отправка отклонена".into());
    }
    let mut flat: Vec<(PathBuf, String, u64)> = Vec::new();
    for p in files {
        collect_files(p, p.parent().unwrap_or(Path::new("")), &mut flat)?;
    }
    if flat.is_empty() {
        return Err("Нет файлов для отправки".into());
    }

    let mut req_files = BTreeMap::new();
    let mut id_to_path = HashMap::new();
    let mut total_bytes = 0u64;
    for (idx, (path, rel, size)) in flat.iter().enumerate() {
        let id = format!("f{idx}");
        total_bytes += *size;
        req_files.insert(
            id.clone(),
            FileMeta {
                id: id.clone(),
                file_name: rel.clone(),
                size: *size,
                file_type: guess_mime(path),
                sha256: None,
                preview: None,
            },
        );
        id_to_path.insert(id, (path.clone(), rel.clone(), *size));
    }

    let prep_body = serde_json::to_vec(&PrepareUploadReq {
        info: me.clone(),
        files: req_files,
    })
    .map_err(|e| e.to_string())?;
    let prep_path = match pin.filter(|p| !p.is_empty()) {
        Some(p) => format!("/api/localsend/v2/prepare-upload?pin={}", encode_query_value(p)?),
        None => "/api/localsend/v2/prepare-upload".into(),
    };

    let (status, resp_bytes) = client_post_bytes(identity, peer, &prep_path, "application/json", &prep_body)?;
    if status == 401 {
        return Err("Получатель требует PIN-код".into());
    }
    if status == 403 {
        return Err("Получатель отклонил передачу".into());
    }
    if status != 200 {
        return Err(format!("Ошибка подготовки LocalSend (HTTP {status})"));
    }
    let prep: PrepareUploadResp =
        serde_json::from_slice(&resp_bytes).map_err(|e| format!("Некорректный ответ: {e}"))?;

    let mut sent_bytes = 0u64;
    let total_files = prep.files.len();
    for (done_files, (fid, token)) in prep.files.into_iter().enumerate() {
        let sid_q = encode_query_value(&prep.session_id)?;
        if cancel.load(Ordering::Relaxed) {
            let _ = client_post_bytes(
                identity,
                peer,
                &format!("/api/localsend/v2/cancel?sessionId={sid_q}"),
                "application/json",
                b"",
            );
            return Err("Отменено".into());
        }
        let Some((path, rel, size)) = id_to_path.get(&fid) else {
            continue;
        };
        let upload_path = format!(
            "/api/localsend/v2/upload?sessionId={sid_q}&fileId={}&token={}",
            encode_query_value(&fid)?,
            encode_query_value(&token)?
        );
        let status = client_post_file(identity, peer, &upload_path, path, *size, cancel, |chunk| {
            sent_bytes += chunk;
            on_progress(TransferProgress {
                file_name: rel.clone(),
                done_bytes: sent_bytes,
                total_bytes,
                done_files,
                total_files,
            });
        })?;
        if status != 200 {
            return Err(format!("Ошибка передачи {rel} (HTTP {status})"));
        }
    }
    Ok(())
}

fn create_unique_part(base_target: &Path, seq_gen: &AtomicU64) -> io::Result<(PathBuf, std::fs::File)> {
    let pid = std::process::id();
    for _ in 0..1024 {
        let seq = seq_gen.fetch_add(1, Ordering::Relaxed);
        let cand = base_target.with_file_name(format!(".ffx-ls-{pid}-{seq}.part"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&cand) {
            Ok(file) => return Ok((cand, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "failed to allocate unique part file"))
}

fn encode_query_value(v: &str) -> Result<String, String> {
    if v.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("Некорректные управляющие символы в запросе".into());
    }
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    Ok(out)
}

fn collect_files(
    path: &Path,
    base: &Path,
    out: &mut Vec<(PathBuf, String, u64)>,
) -> Result<(), String> {
    collect_files_depth(path, base, 0, out)
}

fn collect_files_depth(
    path: &Path,
    base: &Path,
    depth: usize,
    out: &mut Vec<(PathBuf, String, u64)>,
) -> Result<(), String> {
    if depth > MAX_COLLECT_DEPTH {
        return Ok(());
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_file() {
        let rel = path
            .strip_prefix(base)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        out.push((path.to_path_buf(), rel, meta.len()));
    } else if meta.is_dir() {
        for e in std::fs::read_dir(path).map_err(|e| e.to_string())?.flatten() {
            collect_files_depth(&e.path(), base, depth + 1, out)?;
        }
    }
    Ok(())
}

enum PeerStream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Read for PeerStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            PeerStream::Plain(s) => s.read(buf),
            PeerStream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for PeerStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            PeerStream::Plain(s) => s.write(buf),
            PeerStream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            PeerStream::Plain(s) => s.flush(),
            PeerStream::Tls(s) => s.flush(),
        }
    }
}

fn connect_peer(identity: &Identity, peer: &Peer) -> Result<PeerStream, String> {
    let addr = SocketAddr::new(peer.ip, peer.info.port);
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .map_err(|e| format!("Не удалось подключиться к {}: {e}", peer.info.alias))?;
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(60)));
    if peer.info.protocol.eq_ignore_ascii_case("http") {
        if !peer.explicit {
            return Err("Получатель использует незащищённый http; отправка отклонена".into());
        }
        return Ok(PeerStream::Plain(tcp));
    }
    let cfg = client_config(identity, Some(peer.info.fingerprint.clone()))?;
    let sni = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let conn = ClientConnection::new(cfg, sni).map_err(|e| e.to_string())?;
    Ok(PeerStream::Tls(Box::new(StreamOwned::new(conn, tcp))))
}

fn client_post_bytes(
    identity: &Identity,
    peer: &Peer,
    path: &str,
    content_type: &str,
    body: &[u8],
) -> Result<(u16, Vec<u8>), String> {
    let mut stream = connect_peer(identity, peer)?;
    let header = format!(
        "POST {path} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        peer.ip,
        peer.info.port,
        body.len()
    );
    stream.write_all(header.as_bytes()).map_err(|e| e.to_string())?;
    stream.write_all(body).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    read_http_response(stream)
}

fn client_post_file(
    identity: &Identity,
    peer: &Peer,
    path: &str,
    file_path: &Path,
    size: u64,
    cancel: &AtomicBool,
    on_chunk: impl FnMut(u64),
) -> Result<u16, String> {
    let mut stream = connect_peer(identity, peer)?;
    let header = format!(
        "POST {path} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n",
        peer.ip, peer.info.port
    );
    stream.write_all(header.as_bytes()).map_err(|e| e.to_string())?;
    let mut f = std::fs::File::open(file_path).map_err(|e| e.to_string())?;
    stream_file_exact(&mut f, &mut stream, size, cancel, on_chunk)?;
    stream.flush().map_err(|e| e.to_string())?;
    let (status, _) = read_http_response(stream)?;
    Ok(status)
}

/// Streams exactly `expected_size` bytes from `src` to `dst`, detecting if the source
/// file shrinks or grows while being sent (which would violate HTTP Content-Length).
fn stream_file_exact<R: Read, W: Write>(
    src: &mut R,
    dst: &mut W,
    expected_size: u64,
    cancel: &AtomicBool,
    mut on_chunk: impl FnMut(u64),
) -> Result<(), String> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut sent = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Отменено".into());
        }
        let n = src.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        let next = sent.saturating_add(n as u64);
        if next > expected_size {
            return Err("Размер файла изменился во время передачи".into());
        }
        dst.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        sent = next;
        on_chunk(n as u64);
    }
    if sent != expected_size {
        return Err("Размер файла изменился во время передачи".into());
    }
    Ok(())
}

const MAX_RESP_HEADERS: usize = 128;

fn read_http_response<S: Read>(stream: S) -> Result<(u16, Vec<u8>), String> {
    let mut r = BufReader::new(stream);
    let mut status_line = String::new();
    let n = r
        .by_ref()
        .take(MAX_REQ_LINE_BYTES)
        .read_line(&mut status_line)
        .map_err(|e| e.to_string())?;
    if n as u64 >= MAX_REQ_LINE_BYTES && !status_line.ends_with('\n') {
        return Err("Слишком длинная строка ответа".into());
    }
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut content_len: Option<usize> = None;
    let mut headers_seen = 0usize;
    loop {
        let mut line = String::new();
        let n = r
            .by_ref()
            .take(MAX_REQ_LINE_BYTES)
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if n as u64 >= MAX_REQ_LINE_BYTES && !line.ends_with('\n') {
            return Err("Слишком длинный заголовок ответа".into());
        }
        headers_seen += 1;
        if headers_seen > MAX_RESP_HEADERS {
            return Err("Слишком много заголовков ответа".into());
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse().ok();
        }
    }
    let mut body = Vec::new();
    match content_len {
        Some(len) => {
            let cap = len.min(4 * 1024 * 1024);
            body.resize(cap, 0);
            r.read_exact(&mut body).map_err(|e| e.to_string())?;
        }
        None => {
            let _ = r.take(4 * 1024 * 1024).read_to_end(&mut body);
        }
    }
    Ok((code, body))
}

fn write_response<W: Write>(w: &mut W, code: u16, reason: &str, body: &[u8]) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    w.write_all(head.as_bytes())?;
    w.write_all(body)?;
    w.flush()
}

fn read_exact_bounded<R: Read>(r: &mut R, len: usize, max: usize) -> io::Result<Vec<u8>> {
    if len > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "body too large"));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

fn parse_query(q: &str) -> HashMap<String, String> {
    q.split('&')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            Some((k.to_string(), percent_decode(v)))
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn unique_target(wanted: &Path) -> PathBuf {
    if !wanted.exists() {
        return wanted.to_path_buf();
    }
    let parent = wanted.parent().unwrap_or(Path::new(""));
    let name = wanted.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    for n in 2..10_000u32 {
        let candidate = parent.join(folderfox_core::transfer::numbered_name(name, false, n));
        if !candidate.exists() {
            return candidate;
        }
    }
    wanted.to_path_buf()
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn create_unique_part_never_overwrites_or_removes_existing_file() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ff-ls-part-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid = std::process::id();
        let occupied = dir.join(format!(".ffx-ls-{pid}-1.part"));
        std::fs::write(&occupied, b"foreign").unwrap();
        let seq = AtomicU64::new(1);
        let (created, _f) = create_unique_part(&dir.join("target.bin"), &seq).unwrap();
        assert_ne!(created, occupied);
        assert_eq!(std::fs::read(&occupied).unwrap(), b"foreign");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encode_query_value_blocks_crlf_and_encodes_delimiters() {
        assert!(encode_query_value("abc\r\nInjected: 1").is_err());
        assert!(encode_query_value("bad\0val").is_err());
        assert_eq!(encode_query_value("a&b=c d").unwrap(), "a%26b%3Dc%20d");
    }

    #[test]
    fn stream_file_exact_detects_shrink_and_growth() {
        let cancel = AtomicBool::new(false);
        // Exact match succeeds
        let mut out = Vec::new();
        stream_file_exact(&mut &b"hello"[..], &mut out, 5, &cancel, |_| {}).unwrap();
        assert_eq!(out, b"hello");
        // File shrunk below Content-Length
        let mut out = Vec::new();
        assert!(stream_file_exact(&mut &b"hel"[..], &mut out, 5, &cancel, |_| {}).is_err());
        // File grew beyond Content-Length
        let mut out = Vec::new();
        assert!(stream_file_exact(&mut &b"hello!!"[..], &mut out, 5, &cancel, |_| {}).is_err());
    }

    #[test]
    fn incomplete_upload_rejects_short_stream_and_short_content_length() {
        // Truncated TCP stream fails with CopyError::Incomplete
        let mut dst = Vec::new();
        let err = copy_limited(&mut &b"abc"[..], &mut dst, 10, 10, |_| true).unwrap_err();
        assert!(matches!(err, CopyError::Incomplete));
    }

    #[test]
    fn read_http_response_rejects_oversized_header_and_too_many_headers() {
        let huge_status = format!("HTTP/1.1 200 {}\r\n\r\n", "X".repeat(MAX_REQ_LINE_BYTES as usize + 64));
        assert!(read_http_response(huge_status.as_bytes()).is_err());

        let mut many_headers = String::from("HTTP/1.1 200 OK\r\n");
        for i in 0..=MAX_RESP_HEADERS + 5 {
            many_headers.push_str(&format!("X-H-{i}: v\r\n"));
        }
        many_headers.push_str("\r\n");
        assert!(read_http_response(many_headers.as_bytes()).is_err());
    }
}
