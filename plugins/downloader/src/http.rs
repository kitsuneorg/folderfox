//! Files over HTTP in several connections, with resume.
//!
//! A file is cut into pieces; every connection takes the next one, so the
//! file grows from the front and nothing has to be zero-filled far ahead.
//! When none is left, a free connection takes half of what another still has
//! to do. How far each piece has come is saved in the plugin's data folder,
//! the unfinished file lies in the target folder as "name.ffdown".
//!
//! A server that refuses some of the connections gets fewer of them, see
//! [`Hosts`]; the download goes on as long as one of them works.

use std::collections::BTreeMap;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use crate::common::*;

/// Ending of an unfinished file.
pub const PART: &str = ".ffdown";
const CHUNK: std::ops::RangeInclusive<u64> = 1 << 20..=16 << 20;
/// Smaller files come in one piece.
const SPLIT_FROM: u64 = 4 << 20;
/// More would make the list of chunks too long.
const MAX_SIZE: u64 = 1 << 40;
const TRIES: u32 = 6;
/// Refusals in a row after which a connection is one too many.
const REFUSALS: u32 = 2;
/// A piece with less than this left is not shared any more. Its halves are
/// longer than what a connection writes at once.
const SHARE_FROM: u64 = 512 << 10;
/// How long a server's limit is remembered.
const REMEMBER: Duration = Duration::from_secs(24 * 3600);
/// Parts in the picture of a file.
const MAP: usize = 64;
const REDIRECTS: usize = 10;
/// A connection silent for so long is dropped.
const STALL: Duration = Duration::from_secs(45);
const SAVE_EVERY: Duration = Duration::from_secs(5);
const AGENT: &str = concat!("FolderFox/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Request {
    pub url: String,
    pub referer: String,
    pub agent: String,
    /// The `Cookie` header, for the host of `url` only.
    pub cookies: String,
    /// Name the browser gave the file.
    pub name: String,
    /// Never leave https, not even by a redirect.
    pub strict: bool,
}

pub struct Options<'a> {
    pub client: &'a ureq::Agent,
    pub connections: usize,
    pub limit: &'a Arc<Limit>,
    /// Folder for the states of unfinished files.
    pub states: &'a Path,
    /// Folder for a file of this name.
    pub folder: &'a (dyn Fn(&str) -> PathBuf + Sync),
    /// Save web pages too instead of returning `Outcome::Page`.
    pub pages: bool,
    pub hosts: &'a Hosts,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Saved(PathBuf),
    /// The link leads to a web page or the list of a video's pieces.
    Page,
}

#[derive(Default)]
struct Server {
    /// Connections it allows, and until when that is believed (Unix time).
    limit: Option<(usize, u64)>,
    active: usize,
}

/// The servers: how many connections each has now and how many it allows.
#[derive(Default)]
pub struct Hosts {
    /// Keeps the limits for the next time.
    file: Option<PathBuf>,
    list: Mutex<BTreeMap<String, Server>>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Hosts {
    pub fn load(file: PathBuf) -> Self {
        let saved: BTreeMap<String, (usize, u64)> =
            std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let list = saved.into_iter().map(|(host, (n, until))| (host, Server { limit: Some((n.max(1), until)), active: 0 }));
        Self { file: Some(file), list: Mutex::new(list.collect()) }
    }

    /// Connections `host` still takes.
    fn room(&self, host: &str) -> usize {
        let list = lock(&self.list);
        let Some(s) = list.get(host) else { return usize::MAX };
        s.limit.filter(|(_, until)| *until > now()).map_or(usize::MAX, |(n, _)| n.saturating_sub(s.active))
    }

    fn active(&self, host: &str) -> usize {
        lock(&self.list).get(host).map_or(0, |s| s.active)
    }

    /// Counts a connection for as long as the result lives.
    fn enter(&self, host: &str) -> Seat<'_> {
        lock(&self.list).entry(host.into()).or_default().active += 1;
        Seat { hosts: self, host: host.into() }
    }

    /// `host` refused more than `n` connections.
    fn learn(&self, host: &str, n: usize) {
        let mut list = lock(&self.list);
        list.entry(host.into()).or_default().limit = Some((n.max(1), now() + REMEMBER.as_secs()));
        let known: BTreeMap<&String, (usize, u64)> =
            list.iter().filter_map(|(h, s)| Some((h, s.limit.filter(|(_, until)| *until > now())?))).collect();
        if let (Some(file), Ok(json)) = (&self.file, serde_json::to_vec(&known)) {
            let _ = write_private(file, &json);
        }
    }
}

struct Seat<'a> {
    hosts: &'a Hosts,
    host: String,
}

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        if let Some(s) = lock(&self.hosts.list).get_mut(&self.host) {
            s.active = s.active.saturating_sub(1);
        }
    }
}

pub fn client(proxy: &str) -> Result<ureq::Agent, String> {
    let mut config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        // Followed here: cookies must not go to another host.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(60)));
    if !proxy.trim().is_empty() {
        config = config.proxy(Some(ureq::Proxy::new(proxy.trim()).map_err(|e| e.to_string())?));
    }
    Ok(config.build().new_agent())
}

type Response = ureq::http::Response<ureq::Body>;

fn header<'a>(r: &'a Response, name: &str) -> &'a str {
    r.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// Resolves the `Location` of a redirect.
fn join_url(base: &str, to: &str) -> Option<String> {
    // "/go?to=https://x" is not a whole address.
    let full = if to.split(['/', '?', '#']).next().is_some_and(|s| s.ends_with(':')) && to.contains("://") {
        to.to_string()
    } else {
        let (scheme, rest) = base.split_once("://")?;
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..end];
        if let Some(other) = to.strip_prefix("//") {
            format!("{scheme}://{other}")
        } else if to.starts_with('/') {
            format!("{scheme}://{authority}{to}")
        } else {
            let path = rest[end..].split(['?', '#']).next().unwrap_or("");
            let dir = path.rfind('/').map_or("/", |i| &path[..=i]);
            format!("{scheme}://{authority}{dir}{to}")
        }
    };
    let full = full.split('#').next().unwrap_or("").replace(' ', "%20");
    (is_link(&full) && full.to_ascii_lowercase().starts_with("http")).then_some(full)
}

/// Opens a link and follows its redirects; returns where it led.
fn open(
    client: &ureq::Agent,
    req: &Request,
    range: Option<(u64, Option<u64>)>,
    if_range: &str,
) -> Result<(Response, String), String> {
    let mut url = req.url.clone();
    for _ in 0..=REDIRECTS {
        let mut call = client
            .get(&url)
            .header("User-Agent", if req.agent.is_empty() { AGENT } else { &req.agent })
            .header("Accept", "*/*")
            // Compressed answers have no usable length or ranges.
            .header("Accept-Encoding", "identity");
        if !req.referer.is_empty() {
            call = call.header("Referer", &req.referer);
        }
        let https = |url: &str| url.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"));
        let secure = !https(&req.url) || https(&url);
        if !req.cookies.is_empty() && secure && host(&url) == host(&req.url) {
            call = call.header("Cookie", &req.cookies);
        }
        if let Some((from, to)) = range {
            call = call.header("Range", &format!("bytes={from}-{}", to.map(|t| t.to_string()).unwrap_or_default()));
            if !if_range.is_empty() {
                call = call.header("If-Range", if_range);
            }
        }
        let resp = call.call().map_err(error_text)?;
        if !resp.status().is_redirection() {
            return Ok((resp, url));
        }
        url = join_url(&url, header(&resp, "location")).ok_or(t("the server redirects to a wrong address", "сервер перенаправляет на неверный адрес"))?;
        if req.strict && !url.to_ascii_lowercase().starts_with("https://") {
            return Err(t("the server redirects to an unprotected address", "сервер перенаправляет на незащищённый адрес").into());
        }
    }
    Err(t("too many redirects", "слишком много перенаправлений").into())
}

fn error_text(e: ureq::Error) -> String {
    match e {
        ureq::Error::Timeout(_) => t("the server does not answer", "сервер не отвечает").into(),
        ureq::Error::HostNotFound => {
            t("the server was not found, or there is no connection", "сервер не найден или нет связи").into()
        }
        e => e.to_string(),
    }
}

/// `bytes 0-99/1000` → 1000.
fn range_total(value: &str) -> Option<u64> {
    value.rsplit_once('/')?.1.trim().parse().ok()
}

/// File name of a `Content-Disposition`.
fn disposition_name(value: &str) -> Option<String> {
    // The value may hold ";" inside quotes.
    let (mut parts, mut quoted) = (vec![String::new()], false);
    for c in value.chars() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => parts.push(String::new()),
            _ => parts.last_mut()?.push(c),
        }
    }
    let param = |key: &str| {
        parts.iter().skip(1).find_map(|p| {
            let (k, v) = p.split_once('=')?;
            k.trim().eq_ignore_ascii_case(key).then(|| v.trim().to_string())
        })
    };
    let star = param("filename*").and_then(|v| Some(unpercent(v.split_once("''")?.1)));
    star.or_else(|| param("filename").map(|v| if v.contains('%') { unpercent(&v) } else { v })).filter(|n| !n.is_empty())
}

fn name_of(resp: &Response, url: &str, given: &str) -> String {
    if let Some(n) = disposition_name(header(resp, "content-disposition")) {
        return safe_name(&n);
    }
    if !given.is_empty() {
        return safe_name(given);
    }
    let path = url.split_once("://").map_or("", |(_, r)| r).split(['?', '#']).next().unwrap_or("");
    let last = path.split_once('/').map_or("", |(_, p)| p).rsplit('/').next().unwrap_or("");
    let mut name = safe_name(&unpercent(last));
    if !name.contains('.') {
        let kind = header(resp, "content-type").split(';').next().unwrap_or("").trim().to_lowercase();
        let ext = match kind.as_str() {
            "text/html" => "html",
            "text/plain" => "txt",
            "application/pdf" => "pdf",
            "application/zip" => "zip",
            "application/json" => "json",
            "application/x-bittorrent" => "torrent",
            "image/jpeg" => "jpg",
            "image/png" => "png",
            "image/webp" => "webp",
            "image/gif" => "gif",
            "video/mp4" => "mp4",
            "video/webm" => "webm",
            "audio/mpeg" => "mp3",
            _ => "",
        };
        if !ext.is_empty() {
            name = format!("{name}.{ext}");
        }
    }
    name
}

/// A piece of the file: the first `got` bytes of `start..end` are there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Piece {
    start: u64,
    end: u64,
    got: u64,
}

impl Piece {
    fn left(&self) -> u64 {
        (self.end - self.start).saturating_sub(self.got)
    }
}

/// State of an unfinished file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct State {
    url: String,
    part: PathBuf,
    total: u64,
    /// `ETag` or `Last-Modified`: the file on the server is still the same.
    mark: String,
    pieces: Vec<Piece>,
    /// The link was replaced: the bytes are compared before going on.
    moved: bool,
    /// Pieces as 0.3.1 wrote them: their common length, the bytes got of each.
    #[serde(skip_serializing)]
    chunk: u64,
    #[serde(skip_serializing)]
    got: Vec<u64>,
}

impl State {
    fn read(file: &Path) -> Option<State> {
        let mut s: State = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
        if s.pieces.is_empty() && CHUNK.contains(&s.chunk) && s.got.len() as u64 == s.total.div_ceil(s.chunk) {
            s.pieces = cut(s.total, s.chunk);
            s.pieces.iter_mut().zip(&s.got).for_each(|(p, got)| p.got = *got);
        }
        (s.chunk, s.got) = (0, Vec::new());
        Some(s)
    }

    /// The pieces cover the file once, without a gap.
    fn is_whole(&self) -> bool {
        let mut at = 0;
        let fits = self.pieces.iter().all(|p| {
            let good = p.start == at && p.end > p.start && p.got <= p.end - p.start;
            at = p.end;
            good
        });
        fits && at == self.total
    }
}

fn cut(total: u64, chunk: u64) -> Vec<Piece> {
    (0..total.div_ceil(chunk)).map(|i| Piece { start: i * chunk, end: ((i + 1) * chunk).min(total), got: 0 }).collect()
}

/// The pieces while several connections work on them.
struct Table(Mutex<Vec<(Piece, bool)>>);

impl Table {
    fn new(pieces: &[Piece]) -> Self {
        Self(Mutex::new(pieces.iter().map(|p| (*p, false)).collect()))
    }

    /// Work for a free connection: a piece nobody has, else half of the
    /// longest rest.
    fn take(&self) -> Option<usize> {
        let mut list = lock(&self.0);
        if let Some(i) = list.iter().position(|(p, busy)| !busy && p.left() > 0) {
            list[i].1 = true;
            return Some(i);
        }
        let i = (0..list.len()).max_by_key(|i| list[*i].0.left())?;
        let p = list[i].0;
        if p.left() < SHARE_FROM {
            return None;
        }
        let middle = p.start + p.got + p.left() / 2;
        list[i].0.end = middle;
        list.push((Piece { start: middle, end: p.end, got: 0 }, true));
        Some(list.len() - 1)
    }

    fn has_work(&self) -> bool {
        lock(&self.0).iter().any(|(p, busy)| if *busy { p.left() >= SHARE_FROM } else { p.left() > 0 })
    }

    fn release(&self, i: usize) {
        lock(&self.0)[i].1 = false;
    }

    fn get(&self, i: usize) -> Piece {
        lock(&self.0)[i].0
    }

    fn add(&self, i: usize, n: u64) {
        lock(&self.0)[i].0.got += n;
    }

    fn done(&self) -> u64 {
        lock(&self.0).iter().map(|(p, _)| p.got).sum()
    }

    fn pieces(&self) -> Vec<Piece> {
        let mut out: Vec<Piece> = lock(&self.0).iter().map(|(p, _)| *p).collect();
        out.sort_by_key(|p| p.start);
        out
    }

    /// Percent got of each part of the file.
    fn map(&self, total: u64) -> Vec<u8> {
        let step = total as f64 / MAP as f64;
        let mut sums = [0f64; MAP];
        for (p, _) in lock(&self.0).iter().filter(|(p, _)| p.got > 0) {
            let (from, to) = (p.start as f64 / step, (p.start + p.got) as f64 / step);
            for (i, sum) in sums.iter_mut().enumerate().take(to.ceil() as usize).skip(from as usize) {
                *sum += (to.min(i as f64 + 1.) - from.max(i as f64)).max(0.);
            }
        }
        sums.iter().map(|s| (s * 100.).round().min(100.) as u8).collect()
    }
}

fn state_file(states: &Path, url: &str, dir: &Path) -> PathBuf {
    let mut h = sha2::Sha256::new();
    h.update(url.as_bytes());
    h.update([0]);
    h.update(dir.to_string_lossy().as_bytes());
    let hex: String = h.finalize().iter().take(12).map(|b| format!("{b:02x}")).collect();
    states.join(format!("{hex}.json"))
}

/// The body of an answer, read on a thread of its own so that a silent
/// server cannot hold up a pause.
fn stream(resp: Response) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::sync_channel(4);
    std::thread::spawn(move || {
        let mut body = resp.into_body().into_reader();
        let mut buf = vec![0; 64 * 1024];
        loop {
            let part = body.read(&mut buf).map(|n| buf[..n].to_vec());
            let last = !matches!(&part, Ok(b) if !b.is_empty());
            if tx.send(part).is_err() || last {
                return;
            }
        }
    });
    rx
}

enum Cut {
    /// Ended or broke off: the caller knows how much it wanted.
    End(Option<String>),
    Stop(Stop),
}

/// Passes the body to `each` until it ends, `each` says enough, or the job stops.
fn pump(resp: Response, limit: &Limit, ctl: &Ctl, mut each: impl FnMut(&[u8]) -> std::io::Result<bool>) -> Cut {
    let rx = stream(resp);
    let mut heard = Instant::now();
    loop {
        if let Some(stop) = ctl.stop() {
            return Cut::Stop(stop);
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Ok(data)) if data.is_empty() => return Cut::End(None),
            Ok(Ok(data)) => {
                match each(&data) {
                    Ok(true) => {}
                    Ok(false) => return Cut::End(None),
                    Err(e) => return Cut::Stop(Stop::Failed(e.to_string())),
                }
                if let Err(stop) = ctl.sleep(limit.take(data.len())) {
                    return Cut::Stop(stop);
                }
                heard = Instant::now();
            }
            Ok(Err(e)) => return Cut::End(Some(e.to_string())),
            Err(mpsc::RecvTimeoutError::Timeout) if heard.elapsed() > STALL => {
                return Cut::End(Some(t("the server does not answer", "сервер не отвечает").into()));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Cut::End(None),
        }
    }
}

fn status_text(code: u16) -> String {
    match code {
        401 | 403 => t(
            "the server refused access (perhaps you need to sign in; send the link from the browser)",
            "сервер отказал в доступе (возможно, нужен вход: отправьте ссылку из браузера)",
        )
        .into(),
        404 | 410 => t("the file is not there any more", "файла по ссылке больше нет").into(),
        _ => format!("{} {code}", t("the server answered", "ответ сервера")),
    }
}

fn note(rate: f64, left: u64) -> String {
    if rate < 1024. && left > 0 {
        return t("waiting for the server", "жду ответа сервера").into();
    }
    speed_note(rate, left)
}

/// Smoothed speed out of the bytes got so far.
struct Speed {
    at: Instant,
    done: u64,
    rate: f64,
}

impl Speed {
    fn new(done: u64) -> Self {
        Self { at: Instant::now(), done, rate: 0. }
    }

    fn update(&mut self, done: u64) -> f64 {
        let secs = self.at.elapsed().as_secs_f64();
        if secs >= 0.4 {
            let now = done.saturating_sub(self.done) as f64 / secs;
            self.rate = if self.rate == 0. { now } else { self.rate * 0.7 + now * 0.3 };
            (self.at, self.done) = (Instant::now(), done);
        }
        self.rate
    }
}

/// Downloads one file.
pub fn download(req: &Request, opts: &Options, ctl: &Ctl, report: Report) -> Result<Outcome, Stop> {
    let mut wait = 1;
    let asked = host(&req.url);
    let full = || Progress { note: t("waiting for a free connection", "жду свободного соединения").into(), ..Default::default() };
    let (resp, url) = loop {
        while opts.hosts.room(&asked) == 0 {
            report(full());
            ctl.sleep(Duration::from_millis(500))?;
        }
        let last = match open(opts.client, req, Some((0, None)), "") {
            // Other downloads have all the connections the server gives.
            Ok((r, _)) if matches!(r.status().as_u16(), 429 | 503) && opts.hosts.active(&asked) > 0 => {
                drop(r);
                report(full());
                ctl.sleep(Duration::from_secs(3))?;
                continue;
            }
            Ok((r, url)) => match r.status().as_u16() {
                200 | 206 => break (r, url),
                // An empty file has no byte 0.
                416 => match open(opts.client, req, None, "") {
                    Ok((r, url)) if r.status().is_success() => break (r, url),
                    Ok((r, _)) => return failed(status_text(r.status().as_u16())),
                    Err(e) => e,
                },
                code if code < 500 && code != 429 && code != 408 => return failed(status_text(code)),
                code => status_text(code),
            },
            Err(e) => e,
        };
        if wait > 1 << (TRIES - 2) {
            return failed(last);
        }
        ctl.sleep(Duration::from_secs(wait))?;
        wait *= 2;
    };
    let kind = header(&resp, "content-type").to_lowercase();
    let attached = header(&resp, "content-disposition").to_lowercase().starts_with("attachment");
    let page = ["text/html", "application/xhtml", "application/dash+xml"].iter().any(|k| kind.starts_with(k));
    if !opts.pages && !attached && (page || kind.contains("mpegurl")) {
        return Ok(Outcome::Page);
    }
    let ranges = resp.status().as_u16() == 206;
    let total = if ranges {
        range_total(header(&resp, "content-range"))
    } else {
        header(&resp, "content-length").parse().ok()
    };
    let name = name_of(&resp, &url, &req.name);
    let dir = (opts.folder)(&name);
    std::fs::create_dir_all(&dir)?;
    report(Progress { title: name.clone(), total: total.unwrap_or(0), ..Default::default() });
    if total.is_some_and(|t| t > MAX_SIZE) {
        return failed(t("the server names an impossible size", "сервер назвал невозможный размер"));
    }
    let part = match total.filter(|t| ranges && *t >= SPLIT_FROM) {
        Some(total) => {
            let etag = header(&resp, "etag");
            // A weak tag does not promise the same bytes.
            let mark = if etag.is_empty() || etag.starts_with("W/") { header(&resp, "last-modified") } else { etag };
            let mark = mark.to_string();
            drop(resp);
            in_pieces(req, opts, ctl, report, (&dir, &name), &host(&url), (total, mark))?
        }
        None => {
            let _seat = opts.hosts.enter(&host(&url));
            in_one(resp, total, opts, ctl, report, &dir, &name)?
        }
    };
    let path = put(&part, &dir, &name)?;
    mark_as_downloaded(&path);
    Ok(Outcome::Saved(path))
}

/// Gives the finished file its name; a file that has it already stays.
fn put(part: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    loop {
        let path = free_path(dir, name, |p| p.symlink_metadata().is_ok());
        // Unlike a rename, a link never replaces what appeared meanwhile.
        match std::fs::hard_link(part, &path) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            // FAT and some network drives have no links: rename only without replacing.
            Err(_) => match rename_no_replace(part, &path) {
                Ok(()) => return Ok(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            },
        }
    }
}

fn rename_no_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        const MOVEFILE_COPY_ALLOWED: u32 = 0x2;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
        }
        let s: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
        let d: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
        let ok = unsafe { MoveFileExW(s.as_ptr(), d.as_ptr(), MOVEFILE_COPY_ALLOWED) };
        if ok != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(80 | 183)) {
            return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
        }
        return Err(err);
    }
    #[cfg(not(windows))]
    {
        if dst.symlink_metadata().is_ok() {
            return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
        }
        std::fs::rename(src, dst)
    }
}

/// Windows asks before it starts a program from the internet.
pub fn mark_as_downloaded(path: &Path) {
    if cfg!(windows) {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}

fn new_part(dir: &Path, name: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    loop {
        let path = free_path(dir, &format!("{name}{PART}"), |p| p.symlink_metadata().is_ok());
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

/// The answer as it comes. A break means starting over, so there is nothing to keep.
fn in_one(
    resp: Response,
    total: Option<u64>,
    opts: &Options,
    ctl: &Ctl,
    report: Report,
    dir: &Path,
    name: &str,
) -> Result<PathBuf, Stop> {
    let (path, mut file) = new_part(dir, name)?;
    let (mut done, mut speed, mut told) = (0u64, Speed::new(0), Instant::now());
    let cut = pump(resp, opts.limit, ctl, |data| {
        file.write_all(data)?;
        done += data.len() as u64;
        if told.elapsed() > Duration::from_millis(500) {
            told = Instant::now();
            let (rate, left) = (speed.update(done), total.unwrap_or(0).saturating_sub(done));
            let note = note(rate, left);
            report(Progress { done, total: total.unwrap_or(0), note, rate: rate as u64, links: 1, ..Default::default() });
        }
        Ok(true)
    });
    let problem = match cut {
        Cut::Stop(stop) => Some(stop),
        Cut::End(Some(e)) => Some(Stop::Failed(e)),
        Cut::End(None) if total.is_some_and(|t| t != done) => {
            Some(Stop::Failed(t("the connection broke off", "соединение оборвалось").into()))
        }
        Cut::End(None) => None,
    };
    drop(file);
    match problem {
        Some(stop) => {
            let _ = std::fs::remove_file(&path);
            Err(stop)
        }
        None => Ok(path),
    }
}

/// What the connections of one file share.
struct Work<'a> {
    req: &'a Request,
    opts: &'a Options<'a>,
    host: &'a str,
    state: &'a State,
    table: Table,
    /// Stops the connections.
    ctl: Ctl,
    problem: Mutex<Option<Stop>>,
    /// Connections worth having.
    want: AtomicUsize,
    running: AtomicUsize,
    /// The server refused some.
    strict: AtomicBool,
    /// When each running connection got something last.
    heard: Mutex<BTreeMap<usize, Instant>>,
}

impl Work<'_> {
    fn stop(&self, why: Stop) {
        lock(&self.problem).get_or_insert(why);
        self.ctl.cancel.store(true, Ordering::Relaxed);
    }

    /// Connections that get something right now.
    fn alive(&self) -> usize {
        lock(&self.heard).values().filter(|t| t.elapsed() < Duration::from_secs(5)).count()
    }
}

fn in_pieces(
    req: &Request,
    opts: &Options,
    ctl: &Ctl,
    report: Report,
    (dir, name): (&Path, &str),
    host: &str,
    (total, mark): (u64, String),
) -> Result<PathBuf, Stop> {
    let file = state_file(opts.states, &req.url, dir);
    let ours = |s: &State| s.part.parent() == Some(dir) && s.part.to_string_lossy().contains(PART);
    let usable = |s: &State| {
        s.total == total
            && s.is_whole()
            && ours(s)
            && std::fs::symlink_metadata(&s.part).is_ok_and(|m| m.is_file() && m.len() == total)
    };
    let saved = State::read(&file);
    let same = match saved.as_ref().filter(|s| usable(s)) {
        Some(s) if s.mark == mark && !mark.is_empty() => true,
        Some(s) if s.moved => same_bytes(req, opts, s, ctl)?,
        _ => false,
    };
    let mut state = match saved {
        Some(s) if same => s,
        old => {
            if let Some(old) = old.filter(ours) {
                let _ = std::fs::remove_file(old.part);
            }
            let (part, f) = new_part(dir, name)?;
            f.set_len(total).inspect_err(|_| {
                let _ = std::fs::remove_file(&part);
            })?;
            let chunk = (total / (opts.connections.max(1) as u64 * 8)).clamp(*CHUNK.start(), *CHUNK.end());
            State { url: req.url.clone(), part, total, pieces: cut(total, chunk), ..Default::default() }
        }
    };
    (state.mark, state.moved) = (mark, false);
    let connections = opts.connections.clamp(1, 16);
    let work = Work {
        req,
        opts,
        host,
        state: &state,
        table: Table::new(&state.pieces),
        ctl: Ctl::default(),
        problem: Mutex::new(None),
        want: AtomicUsize::new(connections),
        running: AtomicUsize::new(0),
        strict: AtomicBool::new(false),
        heard: Mutex::default(),
    };
    let save = || {
        let Ok(f) = std::fs::File::options().write(true).open(&state.part) else { return };
        // The state must not be ahead of what is on the disk.
        let pieces = work.table.pieces();
        if f.sync_data().is_ok()
            && let Ok(json) = serde_json::to_vec(&State { pieces, ..state.clone() })
        {
            let _ = write_private(&file, &json);
        }
    };
    save();
    std::thread::scope(|scope| {
        let (work, mut next) = (&work, 0);
        let (mut speed, mut saved, mut told) = (Speed::new(work.table.done()), Instant::now(), Instant::now());
        loop {
            let running = work.running.load(Ordering::Acquire);
            let stopped = work.ctl.stop().is_some();
            if running == 0 && (stopped || !work.table.has_work()) {
                break;
            }
            let wanted = running < work.want.load(Ordering::Relaxed) && work.table.has_work();
            // One connection there must be, whatever was learned.
            if !stopped && wanted && (running == 0 || opts.hosts.room(host) > 0) {
                let seat = opts.hosts.enter(host);
                work.running.fetch_add(1, Ordering::AcqRel);
                let me = next;
                next += 1;
                scope.spawn(move || {
                    // Also when it panics: the loop waits for the last one.
                    let _over = Over(&work.running);
                    let _seat = seat;
                    connection(work, me);
                });
                continue;
            }
            std::thread::sleep(Duration::from_millis(30));
            if let Some(stop) = ctl.stop() {
                work.stop(stop);
            }
            if told.elapsed() > Duration::from_millis(500) {
                told = Instant::now();
                let done = work.table.done();
                let rate = speed.update(done);
                let note = note(rate, total.saturating_sub(done));
                let (links, map) = (work.alive() as u32, work.table.map(total));
                report(Progress { done, total, note, rate: rate as u64, links, map, ..Default::default() });
            }
            if saved.elapsed() > SAVE_EVERY {
                saved = Instant::now();
                save();
            }
        }
    });
    let problem = lock(&work.problem).take();
    match problem {
        Some(Stop::Cancelled) => {
            let _ = std::fs::remove_file(&state.part);
            let _ = std::fs::remove_file(&file);
            Err(Stop::Cancelled)
        }
        Some(stop) => {
            save();
            Err(stop)
        }
        None => {
            // It worked with fewer: the refusals were about their number.
            if work.strict.load(Ordering::Relaxed) {
                opts.hosts.learn(host, work.want.load(Ordering::Relaxed));
            }
            std::fs::File::options().write(true).open(&state.part)?.sync_data()?;
            let _ = std::fs::remove_file(&file);
            Ok(state.part)
        }
    }
}

/// Counts a connection off when it ends.
struct Over<'a>(&'a AtomicUsize);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Is what the new link leads to the file begun? Compares a few places.
fn same_bytes(req: &Request, opts: &Options, state: &State, ctl: &Ctl) -> Result<bool, Stop> {
    let begun: Vec<&Piece> = state.pieces.iter().filter(|p| p.got > 0).collect();
    let mut part = std::fs::File::open(&state.part)?;
    // Start, middle and end of what three of the pieces have.
    let mut places = std::collections::BTreeMap::new();
    for i in [0, begun.len() / 2, begun.len().saturating_sub(1)] {
        let Some(p) = begun.get(i) else { return Ok(true) };
        let len = p.got.min(64 << 10);
        for at in [0, (p.got - len) / 2, p.got - len] {
            places.insert(p.start + at, len);
        }
    }
    for (from, len) in places {
        let (r, _) = open(opts.client, req, Some((from, Some(from + len - 1))), "").map_err(Stop::Failed)?;
        if r.status().as_u16() != 206 || range_total(header(&r, "content-range")) != Some(state.total) {
            return Ok(false);
        }
        let mut theirs = Vec::new();
        match pump(r, &Limit::default(), ctl, |data| {
            theirs.extend_from_slice(data);
            Ok((theirs.len() as u64) < len)
        }) {
            Cut::Stop(stop) => return Err(stop),
            Cut::End(Some(e)) => return failed(e),
            Cut::End(None) => {}
        }
        let mut mine = vec![0; len as usize];
        part.seek(SeekFrom::Start(from))?;
        part.read_exact(&mut mine)?;
        if theirs != mine {
            return Ok(false);
        }
    }
    Ok(true)
}

/// One connection: works on pieces until none is left or it is not wanted.
fn connection(work: &Work, me: usize) {
    while let Some(i) = work.table.take() {
        let result = one_piece(work, i, me);
        work.table.release(i);
        lock(&work.heard).remove(&me);
        match result {
            Ok(true) => {}
            Ok(false) => return,
            Err(stop) => return work.stop(stop),
        }
    }
}

/// Gets one piece; false when this connection is one too many.
fn one_piece(work: &Work, i: usize, me: usize) -> Result<bool, Stop> {
    let (table, state, ctl) = (&work.table, work.state, &work.ctl);
    let mut file = std::fs::File::options().write(true).open(&state.part)?;
    let (mut tries, mut refused) = (0, 0);
    loop {
        let piece = table.get(i);
        if piece.left() == 0 {
            return Ok(true);
        }
        let (from, to) = (piece.start + piece.got, piece.end - 1);
        let error = match open(work.opts.client, work.req, Some((from, Some(to))), &state.mark) {
            Ok((r, _)) if r.status().as_u16() == 206 => {
                let range = header(&r, "content-range").to_string();
                let right = range.trim_start_matches("bytes").trim().starts_with(&format!("{from}-"));
                if !right || range_total(&range).is_some_and(|t| t != state.total) {
                    return failed(t("the server sends the wrong part of the file", "сервер отдаёт не ту часть файла"));
                }
                file.seek(SeekFrom::Start(from))?;
                let end = pump(r, work.opts.limit, ctl, |data| {
                    // Its end may have come closer: another connection took the rest.
                    let left = table.get(i).left();
                    let data = &data[..data.len().min(left as usize)];
                    file.write_all(data)?;
                    table.add(i, data.len() as u64);
                    lock(&work.heard).insert(me, Instant::now());
                    Ok((data.len() as u64) < left)
                });
                if table.get(i).got > piece.got {
                    (tries, refused) = (0, 0);
                }
                match end {
                    Cut::Stop(stop) => return Err(stop),
                    Cut::End(None) if table.get(i).left() == 0 => return Ok(true),
                    Cut::End(e) => e.unwrap_or_else(|| t("the connection broke off", "соединение оборвалось").into()),
                }
            }
            Ok((r, _)) if r.status().is_success() => {
                return failed(t(
                    "the file on the server has changed, start the download again",
                    "файл на сервере изменился, начните загрузку заново",
                ));
            }
            Ok((r, _)) => {
                let code = r.status().as_u16();
                // Servers that count connections answer so to the extra ones.
                if code < 500 && !matches!(code, 403 | 408 | 429) {
                    return failed(status_text(code));
                }
                refused += matches!(code, 403 | 429 | 503) as u32;
                let others = work.alive();
                if refused >= REFUSALS && others > 0 {
                    work.want.fetch_min(others, Ordering::Relaxed);
                    work.strict.store(true, Ordering::Relaxed);
                    if matches!(code, 429 | 503) {
                        work.opts.hosts.learn(work.host, others);
                    }
                    return Ok(false);
                }
                status_text(code)
            }
            Err(e) => e,
        };
        tries += 1;
        if tries >= TRIES {
            let others = work.alive();
            if others == 0 {
                return failed(error);
            }
            work.want.fetch_min(others, Ordering::Relaxed);
            return Ok(false);
        }
        ctl.sleep(Duration::from_secs(1 << (tries - 1)))?;
    }
}

/// Lets a new link go on with the unfinished file of the old one.
pub fn move_state(states: &Path, old: &str, new: &str, dir: &Path) {
    let file = state_file(states, old, dir);
    if let Some(state) = State::read(&file).filter(|s| s.url == old) {
        let state = State { url: new.into(), moved: true, ..state };
        if let Ok(json) = serde_json::to_vec(&state)
            && write_private(&state_file(states, new, dir), &json).is_ok()
            && old != new
        {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// SHA-256 of a file in lowercase hex.
pub fn sha256(path: &Path, ctl: &Ctl, report: Report) -> Result<String, Stop> {
    let mut file = std::fs::File::open(path)?;
    let total = file.metadata()?.len();
    let (mut h, mut buf, mut done, mut told) = (sha2::Sha256::new(), vec![0; 1 << 20], 0u64, Instant::now());
    loop {
        if let Some(stop) = ctl.stop() {
            return Err(stop);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect());
        }
        h.update(&buf[..n]);
        done += n as u64;
        if told.elapsed() > Duration::from_millis(500) {
            told = Instant::now();
            report(Progress { done, total, note: t("checking SHA-256", "проверяю SHA-256").into(), ..Default::default() });
        }
    }
}

/// Removes what is left of the unfinished files of a link.
pub fn forget(states: &Path, url: &str) {
    for file in std::fs::read_dir(states).into_iter().flatten().flatten().map(|e| e.path()) {
        if let Some(s) = State::read(&file).filter(|s| s.url == url) {
            if s.part.file_name().is_some_and(|n| n.to_string_lossy().contains(PART)) {
                let _ = std::fs::remove_file(&s.part);
            }
            let _ = std::fs::remove_file(&file);
        }
    }
}

/// A small text or a program, whole in memory.
pub fn fetch(client: &ureq::Agent, url: &str, max: u64, ctl: &Ctl, report: Report) -> Result<Vec<u8>, Stop> {
    let req = Request { url: url.into(), strict: url.starts_with("https://"), ..Default::default() };
    let (resp, _) = open(client, &req, None, "").map_err(Stop::Failed)?;
    if !resp.status().is_success() {
        return failed(status_text(resp.status().as_u16()));
    }
    let total: u64 = header(&resp, "content-length").parse().unwrap_or(0);
    let (mut out, mut told) = (Vec::new(), Instant::now());
    let cut = pump(resp, &Limit::default(), ctl, |data| {
        out.extend_from_slice(data);
        if told.elapsed() > Duration::from_millis(500) {
            told = Instant::now();
            report(Progress { done: out.len() as u64, total, ..Default::default() });
        }
        Ok(out.len() as u64 <= max)
    });
    match cut {
        Cut::Stop(stop) => Err(stop),
        Cut::End(Some(e)) => failed(e),
        Cut::End(None) if out.len() as u64 > max || (total > 0 && total != out.len() as u64) => {
            failed(t("the connection broke off", "соединение оборвалось"))
        }
        Cut::End(None) => Ok(out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::io::{BufRead as _, BufReader};
    use std::net::TcpListener;

    /// A server with the file `body`. `flaky`: breaks off every other answer.
    fn serve(body: Vec<u8>, ranges: bool, flaky: bool) -> String {
        serve_with(body, ranges, flaky, usize::MAX, "v1")
    }

    /// `most`: answers 503 to connections above this number and is slow.
    fn serve_with(body: Vec<u8>, ranges: bool, flaky: bool, most: usize, tag: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/dir/%D1%84.bin?x=1", listener.local_addr().unwrap());
        let (body, count, open) = (Arc::new(body), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, body, count, open) = (stream.unwrap(), body.clone(), count.clone(), open.clone());
                std::thread::spawn(move || {
                    let mut range = None;
                    for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                        let Ok(line) = line else { return };
                        if line.is_empty() {
                            break;
                        }
                        if let Some(r) = line.to_lowercase().strip_prefix("range: bytes=") {
                            let (a, b) = r.split_once('-').unwrap();
                            let end = b.parse::<usize>().unwrap_or(body.len().saturating_sub(1));
                            range = Some((a.parse::<usize>().unwrap(), end.min(body.len().saturating_sub(1))));
                        }
                    }
                    let n = count.fetch_add(1, Ordering::SeqCst);
                    if open.fetch_add(1, Ordering::SeqCst) >= most {
                        let _ = stream.write_all(b"HTTP/1.1 503 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        open.fetch_sub(1, Ordering::SeqCst);
                        return;
                    }
                    let head = format!("ETag: \"{tag}\"\r\nConnection: close\r\nContent-Type: application/octet-stream\r\n");
                    let (head, data) = match range.filter(|_| ranges) {
                        Some((a, b)) => (
                            format!(
                                "HTTP/1.1 206 OK\r\n{head}Content-Range: bytes {a}-{b}/{}\r\nContent-Length: {}\r\n\r\n",
                                body.len(),
                                b - a + 1
                            ),
                            &body[a..=b],
                        ),
                        None => (format!("HTTP/1.1 200 OK\r\n{head}Content-Length: {}\r\n\r\n", body.len()), &body[..]),
                    };
                    let data = if flaky && n % 2 == 1 { &data[..data.len() / 2] } else { data };
                    let _ = stream.write_all(head.as_bytes());
                    for part in data.chunks(64 << 10) {
                        if stream.write_all(part).is_err() {
                            break;
                        }
                        if most != usize::MAX {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                    }
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        url
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-http-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("states")).unwrap();
        dir
    }

    fn get(url: &str, dir: &Path, limit: u64, ctl: &Ctl, report: Report) -> Result<Outcome, Stop> {
        get_with(url, dir, limit, ctl, report, &Hosts::default())
    }

    fn get_with(url: &str, dir: &Path, limit: u64, ctl: &Ctl, report: Report, hosts: &Hosts) -> Result<Outcome, Stop> {
        let (client, limiter) = (client("").unwrap(), Arc::new(Limit::default()));
        limiter.rate.store(limit, Ordering::Relaxed);
        let folder = |_: &str| dir.to_path_buf();
        let opts = Options {
            client: &client,
            connections: 4,
            limit: &limiter,
            states: &dir.join("states"),
            folder: &folder,
            pages: false,
            hosts,
        };
        download(&Request { url: url.into(), ..Default::default() }, &opts, ctl, report)
    }

    fn sample(len: usize) -> Vec<u8> {
        (0..len as u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect()
    }

    #[test]
    fn small_and_unranged_files_come_whole() {
        for (len, ranges) in [(0, false), (10, true), (6 << 20, false)] {
            let dir = scratch(&format!("one-{len}"));
            let body = sample(len);
            let url = serve(body.clone(), ranges, false);
            let path = dir.join("ф.bin");
            assert_eq!(get(&url, &dir, 0, &Ctl::default(), &|_| {}), Ok(Outcome::Saved(path.clone())));
            assert!(std::fs::read(&path).unwrap() == body);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn chunks_survive_broken_connections() {
        let dir = scratch("flaky");
        let body = sample((9 << 20) + 123);
        let url = serve(body.clone(), true, true);
        std::fs::write(dir.join("ф.bin"), b"mine").unwrap();
        let path = dir.join("ф (1).bin");
        assert_eq!(get(&url, &dir, 0, &Ctl::default(), &|_| {}), Ok(Outcome::Saved(path.clone())));
        assert!(std::fs::read(&path).unwrap() == body);
        assert_eq!(std::fs::read(dir.join("ф.bin")).unwrap(), b"mine");
        assert_eq!(std::fs::read_dir(dir.join("states")).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_paused_file_goes_on_where_it_was() {
        let dir = scratch("pause");
        let body = sample(8 << 20);
        let url = serve(body.clone(), true, false);
        let ctl = Ctl::default();
        let half = |p: Progress| {
            if p.done > 2 << 20 {
                ctl.pause.store(true, Ordering::Relaxed);
            }
        };
        assert_eq!(get(&url, &dir, 4 << 20, &ctl, &half), Err(Stop::Paused));
        let first = AtomicU64::new(0);
        let note = |p: Progress| {
            let _ = first.compare_exchange(0, p.done, Ordering::Relaxed, Ordering::Relaxed);
        };
        assert!(matches!(get(&url, &dir, 4 << 20, &Ctl::default(), &note), Ok(Outcome::Saved(_))));
        assert!(first.load(Ordering::Relaxed) > 2 << 20);
        assert!(std::fs::read(dir.join("ф.bin")).unwrap() == body);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_strict_server_gets_fewer_connections() {
        let dir = scratch("strict");
        let body = sample(24 << 20);
        let url = serve_with(body.clone(), true, false, 2, "v1");
        let file = dir.join("hosts.json");
        let hosts = Hosts::load(file.clone());
        let path = dir.join("ф.bin");
        assert_eq!(get_with(&url, &dir, 0, &Ctl::default(), &|_| {}, &hosts), Ok(Outcome::Saved(path.clone())));
        assert!(std::fs::read(&path).unwrap() == body);
        // Remembered, also for the next start; nothing counts as open any more.
        let again = Hosts::load(file);
        let room = again.room(&host(&url));
        assert!((1..=2).contains(&room), "{room}");
        assert_eq!(hosts.active(&host(&url)), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_free_connection_takes_half_of_the_rest() {
        let table = Table::new(&cut(10 << 20, 8 << 20));
        assert_eq!((table.take(), table.take()), (Some(0), Some(1)));
        table.add(0, 2 << 20);
        assert_eq!(table.take(), Some(2));
        assert_eq!((table.get(0).end, table.get(2)), (5 << 20, Piece { start: 5 << 20, end: 8 << 20, got: 0 }));
        let whole = State { total: 10 << 20, pieces: table.pieces(), ..Default::default() };
        assert!(whole.is_whole());
        assert_eq!(table.map(10 << 20)[0], 100);
        assert_eq!(table.map(10 << 20)[MAP - 1], 0);
        // What is nearly done is left alone.
        let small = Table::new(&cut(300 << 10, 1 << 20));
        assert!(small.take().is_some() && small.take().is_none());
        small.release(0);
        assert_eq!(small.take(), Some(0));
    }

    #[test]
    fn a_new_link_goes_on_with_the_old_file() {
        let dir = scratch("moved");
        let body = sample(8 << 20);
        let old = serve(body.clone(), true, false);
        let pause = |ctl: &Ctl, p: Progress| {
            if p.done > 2 << 20 {
                ctl.pause.store(true, Ordering::Relaxed);
            }
        };
        let begin = || {
            let ctl = Ctl::default();
            assert_eq!(get(&old, &dir, 4 << 20, &ctl, &|p| pause(&ctl, p)), Err(Stop::Paused));
        };
        let go_on = |new: &str| {
            move_state(&dir.join("states"), &old, new, &dir);
            let first = AtomicU64::new(0);
            let note = |p: Progress| {
                let _ = first.compare_exchange(0, p.done, Ordering::Relaxed, Ordering::Relaxed);
            };
            let Ok(Outcome::Saved(path)) = get(new, &dir, 4 << 20, &Ctl::default(), &note) else { panic!() };
            let data = std::fs::read(&path).unwrap();
            std::fs::remove_file(path).unwrap();
            (first.into_inner(), data)
        };
        // The same file with another tag.
        begin();
        let (first, data) = go_on(&serve_with(body.clone(), true, false, usize::MAX, "v2"));
        assert!(first > 2 << 20 && data == body);
        // Another file of the same length starts over.
        begin();
        let other: Vec<u8> = body.iter().map(|b| b ^ 1).collect();
        let (_, data) = go_on(&serve_with(other.clone(), true, false, usize::MAX, "v3"));
        assert!(data == other);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn states_of_the_last_version_are_read() {
        let dir = scratch("old");
        let file = dir.join("s.json");
        let text = format!(r#"{{"url":"u","part":"/d/a.ffdown","total":{},"mark":"m","chunk":{},"got":[5,0,7]}}"#, 5 << 20, 2 << 20);
        std::fs::write(&file, text).unwrap();
        let s = State::read(&file).unwrap();
        assert!(s.is_whole() && s.pieces.len() == 3 && s.pieces[2] == Piece { start: 4 << 20, end: 5 << 20, got: 7 });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cancel_leaves_nothing() {
        let dir = scratch("cancel");
        let url = serve(sample(8 << 20), true, false);
        let ctl = Ctl::default();
        let stop = |p: Progress| ctl.cancel.store(p.done > 0, Ordering::Relaxed);
        assert_eq!(get(&url, &dir, 4 << 20, &ctl, &stop), Err(Stop::Cancelled));
        assert_eq!(std::fs::read_dir(dir.join("states")).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_from_headers() {
        assert_eq!(disposition_name("attachment; filename=\"a; b.zip\"").as_deref(), Some("a; b.zip"));
        assert_eq!(
            disposition_name("attachment; filename=\"x.txt\"; filename*=UTF-8''%D1%84.txt").as_deref(),
            Some("ф.txt")
        );
        assert_eq!(disposition_name("inline"), None);
    }

    #[test]
    fn redirects_are_resolved() {
        let base = "https://a.example/x/y?z=1";
        assert_eq!(join_url(base, "/q").as_deref(), Some("https://a.example/q"));
        assert_eq!(join_url(base, "/go?to=https://c.example").as_deref(), Some("https://a.example/go?to=https://c.example"));
        assert_eq!(join_url(base, "http://c.example/z").as_deref(), Some("http://c.example/z"));
        assert_eq!(join_url(base, "w").as_deref(), Some("https://a.example/x/w"));
        assert_eq!(join_url(base, "//b.example/c").as_deref(), Some("https://b.example/c"));
        assert_eq!(join_url(base, "file:///etc/passwd"), None);
    }
}
