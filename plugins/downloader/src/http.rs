//! Files over HTTP in several connections, with resume.
//!
//! A file is cut into chunks; every connection takes the next one, so the
//! file grows from the front and nothing has to be zero-filled far ahead.
//! How far each chunk has come is saved in the plugin's data folder, the
//! unfinished file lies in the target folder as "name.ffdown".

use std::collections::VecDeque;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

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
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Saved(PathBuf),
    /// The link leads to a web page, not to a file.
    Page,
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
        let secure = !req.url.starts_with("https://") || url.starts_with("https://");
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

/// State of an unfinished file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct State {
    url: String,
    part: PathBuf,
    total: u64,
    /// `ETag` or `Last-Modified`: the file on the server is still the same.
    mark: String,
    chunk: u64,
    /// Bytes got of each chunk, from its start.
    got: Vec<u64>,
}

impl State {
    fn len_of(&self, i: usize) -> u64 {
        self.chunk.min(self.total - i as u64 * self.chunk)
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
    let (resp, url) = loop {
        let last = match open(opts.client, req, Some((0, None)), "") {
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
    if !opts.pages && !attached && (kind.starts_with("text/html") || kind.starts_with("application/xhtml")) {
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
            in_chunks(req, opts, ctl, report, &dir, &name, (total, mark))?
        }
        None => in_one(resp, total, opts, ctl, report, &dir, &name)?,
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
            // FAT and some network drives have no links.
            Err(_) => return std::fs::rename(part, &path).map(|()| path),
        }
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
            report(Progress { done, total: total.unwrap_or(0), note, ..Default::default() });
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

fn in_chunks(
    req: &Request,
    opts: &Options,
    ctl: &Ctl,
    report: Report,
    dir: &Path,
    name: &str,
    (total, mark): (u64, String),
) -> Result<PathBuf, Stop> {
    let file = state_file(opts.states, &req.url, dir);
    let saved: Option<State> = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let ours = |s: &State| s.part.parent() == Some(dir) && s.part.to_string_lossy().contains(PART);
    let usable = |s: &State| {
        s.total == total
            && s.mark == mark
            && !mark.is_empty()
            && CHUNK.contains(&s.chunk)
            && s.got.len() as u64 == total.div_ceil(s.chunk)
            && s.got.iter().enumerate().all(|(i, g)| *g <= s.len_of(i))
            && ours(s)
            && std::fs::symlink_metadata(&s.part).is_ok_and(|m| m.is_file() && m.len() == total)
    };
    let state = match saved {
        Some(s) if usable(&s) => s,
        old => {
            if let Some(old) = old.filter(ours) {
                let _ = std::fs::remove_file(old.part);
            }
            let (part, f) = new_part(dir, name)?;
            f.set_len(total).inspect_err(|_| {
                let _ = std::fs::remove_file(&part);
            })?;
            let chunk = (total / (opts.connections.max(1) as u64 * 8)).clamp(*CHUNK.start(), *CHUNK.end());
            let got = vec![0; total.div_ceil(chunk) as usize];
            State { url: req.url.clone(), part, total, mark, chunk, got }
        }
    };
    let got: Vec<AtomicU64> = state.got.iter().map(|g| AtomicU64::new(*g)).collect();
    let todo: VecDeque<usize> = (0..got.len()).filter(|i| state.got[*i] < state.len_of(*i)).collect();
    let workers = opts.connections.clamp(1, 16).min(todo.len());
    let todo = Mutex::new(todo);
    let (active, problem) = (AtomicUsize::new(workers), Mutex::new(None::<Stop>));
    // Ends the other connections once one has failed for good.
    let own = Ctl::default();
    let save = || {
        let Ok(f) = std::fs::File::options().write(true).open(&state.part) else { return };
        // The state must not be ahead of what is on the disk.
        let seen: Vec<u64> = got.iter().map(|g| g.load(Ordering::Acquire)).collect();
        if f.sync_data().is_ok()
            && let Ok(json) = serde_json::to_vec(&State { got: seen, ..state.clone() })
        {
            let _ = write_private(&file, &json);
        }
    };
    save();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let Some(i) = lock(&todo).pop_front() else { break };
                    if let Err(stop) = one_chunk(req, opts, &own, &state, i, &got[i]) {
                        lock(&problem).get_or_insert(stop);
                        own.cancel.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                active.fetch_sub(1, Ordering::Relaxed);
            });
        }
        let sum = || got.iter().map(|g| g.load(Ordering::Relaxed)).sum::<u64>();
        let (mut speed, mut saved, mut told) = (Speed::new(sum()), Instant::now(), Instant::now());
        while active.load(Ordering::Relaxed) > 0 {
            std::thread::sleep(Duration::from_millis(50));
            if let Some(stop) = ctl.stop() {
                lock(&problem).get_or_insert(stop);
                own.cancel.store(true, Ordering::Relaxed);
            }
            if told.elapsed() > Duration::from_millis(500) {
                told = Instant::now();
                let done = sum();
                let note = note(speed.update(done), total.saturating_sub(done));
                report(Progress { done, total, note, ..Default::default() });
            }
            if saved.elapsed() > SAVE_EVERY {
                saved = Instant::now();
                save();
            }
        }
    });
    match problem.into_inner().unwrap_or_else(|e| e.into_inner()) {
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
            std::fs::File::options().write(true).open(&state.part)?.sync_data()?;
            let _ = std::fs::remove_file(&file);
            Ok(state.part)
        }
    }
}

fn one_chunk(
    req: &Request,
    opts: &Options,
    ctl: &Ctl,
    state: &State,
    i: usize,
    got: &AtomicU64,
) -> Result<(), Stop> {
    let (start, len) = (i as u64 * state.chunk, state.len_of(i));
    let mut file = std::fs::File::options().write(true).open(&state.part)?;
    let mut tries = 0;
    loop {
        let have = got.load(Ordering::Relaxed);
        if have >= len {
            return Ok(());
        }
        let (from, to) = (start + have, start + len - 1);
        let error = match open(opts.client, req, Some((from, Some(to))), &state.mark) {
            Ok((r, _)) if r.status().as_u16() == 206 => {
                let range = header(&r, "content-range").to_string();
                let right = range.trim_start_matches("bytes").trim().starts_with(&format!("{from}-"));
                if !right || range_total(&range).is_some_and(|t| t != state.total) {
                    return failed(t("the server sends the wrong part of the file", "сервер отдаёт не ту часть файла"));
                }
                file.seek(SeekFrom::Start(from))?;
                let cut = pump(r, opts.limit, ctl, |data| {
                    let have = got.load(Ordering::Relaxed);
                    let data = &data[..data.len().min((len - have) as usize)];
                    file.write_all(data)?;
                    got.store(have + data.len() as u64, Ordering::Release);
                    Ok(have + (data.len() as u64) < len)
                });
                if got.load(Ordering::Relaxed) > have {
                    tries = 0;
                }
                match cut {
                    Cut::Stop(stop) => return Err(stop),
                    Cut::End(None) if got.load(Ordering::Relaxed) >= len => return Ok(()),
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
                status_text(code)
            }
            Err(e) => e,
        };
        tries += 1;
        if tries >= TRIES {
            return failed(error);
        }
        ctl.sleep(Duration::from_secs(1 << (tries - 1)))?;
    }
}

/// Removes what is left of the unfinished files of a link.
pub fn forget(states: &Path, url: &str) {
    for file in std::fs::read_dir(states).into_iter().flatten().flatten().map(|e| e.path()) {
        let state: Option<State> = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok());
        if let Some(s) = state.filter(|s| s.url == url) {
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
    use std::io::{BufRead as _, BufReader};
    use std::net::TcpListener;

    /// A server with the file `body`. `flaky`: breaks off every other answer.
    fn serve(body: Vec<u8>, ranges: bool, flaky: bool) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/dir/%D1%84.bin?x=1", listener.local_addr().unwrap());
        let (body, count) = (Arc::new(body), Arc::new(AtomicUsize::new(0)));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, body, count) = (stream.unwrap(), body.clone(), count.clone());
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
                    let head = "ETag: \"v1\"\r\nConnection: close\r\nContent-Type: application/octet-stream\r\n";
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
                    let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(data));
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
