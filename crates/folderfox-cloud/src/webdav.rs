//! WebDAV client supporting Nextcloud, OwnCloud, Cloudreve WebDAV, and generic
//! WebDAV servers (`PROPFIND`, `GET`, `PUT`, `MKCOL`, `DELETE`).

use std::path::Path;

use base64::Engine as _;
use ureq::http::{Response, Uri};
use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{CANCELLED, CloudKind, CloudProfile, Progress, ProgressReader, RemoteEntry, copy_with};

fn auth_header(p: &CloudProfile) -> Option<String> {
    if p.username.is_empty() && p.secret.is_empty() {
        return None;
    }
    let raw = format!("{}:{}", p.username, p.secret);
    let b64 = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
    Some(format!("Basic {b64}"))
}

/// Agent for WebDAV verbs (`PROPFIND`, `MKCOL`, `MOVE`), which ureq refuses
/// unless non-standard methods are allowed.
fn dav_agent() -> ureq::Agent {
    crate::ensure_tls_provider();
    ureq::Agent::config_builder()
        .max_redirects(0)
        .allow_non_standard_methods(true)
        .timeout_connect(Some(crate::HTTP_CONNECT_TIMEOUT))
        .timeout_send_request(Some(crate::HTTP_SEND_REQUEST_TIMEOUT))
        .timeout_recv_response(Some(crate::HTTP_RESPONSE_TIMEOUT))
        .timeout_recv_body(Some(crate::HTTP_API_BODY_TIMEOUT))
        .timeout_per_read(Some(crate::HTTP_IDLE_TIMEOUT))
        .timeout_global(Some(crate::HTTP_API_TIMEOUT))
        .build()
        .into()
}

/// Agent for file bodies: no overall deadline (large files), only per-phase
/// and per-read/write idle timeouts, so a dead server fails cleanly while an
/// active transfer keeps streaming.
fn transfer_agent() -> ureq::Agent {
    crate::ensure_tls_provider();
    ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_connect(Some(crate::HTTP_CONNECT_TIMEOUT))
        .timeout_send_request(Some(crate::HTTP_SEND_REQUEST_TIMEOUT))
        .timeout_recv_response(Some(crate::HTTP_RESPONSE_TIMEOUT))
        .timeout_per_read(Some(crate::HTTP_IDLE_TIMEOUT))
        .timeout_per_write(Some(crate::HTTP_IDLE_TIMEOUT))
        .build()
        .into()
}

// Resolve before rebuilding the request with credentials. Compare the entire
// authority so that redirects cannot switch ports or introduce userinfo.
fn redirect_target(from: &Uri, location: &str) -> Option<Uri> {
    let location = location.split('#').next()?.trim();
    let scheme = from.scheme_str()?;
    let authority = from.authority()?;
    let next: Uri = if location.starts_with("//") {
        format!("{scheme}:{location}").parse().ok()?
    } else if location.split(['/', '?']).next()?.contains(':') {
        location.parse().ok()?
    } else {
        let path = if location.starts_with('/') {
            location.to_owned()
        } else if location.starts_with('?') {
            format!("{}{location}", from.path())
        } else if !location.is_empty() {
            let (dir, _) = from.path().rsplit_once('/')?;
            format!("{dir}/{location}")
        } else {
            return None;
        };
        Uri::builder().scheme(scheme).authority(authority.clone()).path_and_query(path).build().ok()?
    };
    let secure = next.scheme_str()? == "https" || (scheme == "http" && next.scheme_str()? == "http");
    (secure && next.authority()? == authority && !authority.as_str().contains('@')).then_some(next)
}

/// Replaces the userinfo part of every URL in a message with `***` so a
/// username or password typed into an endpoint never reaches an error text
/// (and from there a log or report).
fn redact_url_credentials(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .char_indices()
            .find(|&(_, c)| {
                c == '/' || c == '?' || c == '#' || c.is_whitespace()
                    || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | '}')
            })
            .map_or(tail.len(), |(j, _)| j);
        let (authority, after) = tail.split_at(end);
        if let Some(at) = authority.rfind('@') {
            let (_, host) = authority.split_at(at);
            out.push_str("***");
            out.push_str(host);
        } else {
            out.push_str(authority);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

fn dav_error(prefix: &str, e: impl std::fmt::Display) -> String {
    redact_url_credentials(&format!("{prefix}: {e}"))
}

fn follow_redirects(
    url: &str,
    mut send: impl FnMut(&Uri) -> Result<Response<ureq::Body>, String>,
) -> Result<Response<ureq::Body>, String> {
    let mut uri = url.parse::<Uri>().map_err(|e| dav_error("WebDAV build error", e))?;
    for hop in 0..=5 {
        let response = send(&uri)?;
        if !response.status().is_redirection() {
            return Ok(response);
        }
        if hop == 5 || !matches!(response.status().as_u16(), 301 | 302 | 307 | 308) {
            break;
        }
        uri = response.headers().get("location")
            .and_then(|v| v.to_str().ok())
            .and_then(|location| redirect_target(&uri, location))
            .ok_or("WebDAV: небезопасный или некорректный редирект")?;
    }
    Err("WebDAV: неподдерживаемый редирект или слишком много перенаправлений".into())
}

fn base_url(p: &CloudProfile) -> String {
    let ep = p.endpoint.trim_end_matches('/');
    // Nextcloud convenience: if user only entered `https://nc.example.com`, expand to WebDAV root.
    if p.kind == CloudKind::Nextcloud && !ep.contains("/remote.php/dav") && !p.username.is_empty() {
        format!("{ep}/remote.php/dav/files/{}", encode_segment(&p.username))
    } else {
        ep.to_string()
    }
}

fn full_url(p: &CloudProfile, rel_path: &str) -> String {
    let base = base_url(p);
    let root = p.root_path.trim_matches('/');
    let rel = rel_path.trim_matches('/');
    let mut url = base;
    for part in root.split('/').chain(rel.split('/')).filter(|s| !s.is_empty()) {
        url.push('/');
        url.push_str(&encode_segment(part));
    }
    url
}

fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes `%XX` escapes on bytes (a stray `%` or a multi-byte character
/// after it is kept as is).
fn decode_percent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex_val(b[i + 1]), hex_val(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The decoded path of a URL or href without scheme, host and edge slashes.
fn url_path(u: &str) -> String {
    let (rest, has_scheme) = match u.split_once("://") {
        Some((_, rest)) => (rest, true),
        None => (u, false),
    };
    let path = if has_scheme {
        rest.find('/').map_or("", |j| rest.split_at(j).1)
    } else {
        rest
    };
    decode_percent(path.split(['?', '#']).next().unwrap_or("")).trim_matches('/').to_string()
}

pub fn list(p: &CloudProfile, rel_path: &str) -> Result<Vec<RemoteEntry>, String> {
    let url = format!("{}/", full_url(p, rel_path).trim_end_matches('/'));
    let propfind_body = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:resourcetype/>
    <d:getcontentlength/>
    <d:getlastmodified/>
  </d:prop>
</d:propfind>"#;

    let agent = dav_agent();
    let mut resp = follow_redirects(&url, |uri| {
        let mut builder = ureq::http::Request::builder()
            .method("PROPFIND")
            .uri(uri.clone())
            .header("Depth", "1")
            .header("Content-Type", "application/xml; charset=utf-8");
        if let Some(auth) = auth_header(p) {
            builder = builder.header("Authorization", auth);
        }
        let req = builder
            .body(propfind_body)
            .map_err(|e| dav_error("WebDAV build error", e))?;
        agent
            .run(req)
            .map_err(|e| dav_error("WebDAV PROPFIND error", e))
    })?;
    let xml = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| dav_error("WebDAV read error", e))?;
    parse_multistatus(&xml, rel_path, &url_path(&url))
}

/// `&amp;`, `&#39;` and the like as text; an unknown one stays as written.
pub(crate) fn xml_ref(r: &quick_xml::events::BytesRef) -> String {
    let whole = format!("&{};", &**r);
    quick_xml::escape::unescape(&whole).map(|s| s.into_owned()).unwrap_or(whole)
}

/// Reads a `PROPFIND` answer. `self_path` is the URL path that was asked
/// for: the response with that href is the folder itself and is left out. If
/// none matches (a server that rewrites hrefs), only a leading folder
/// response is dropped, so a file is never lost.
pub fn parse_multistatus(xml: &str, rel_path: &str, self_path: &str) -> Result<Vec<RemoteEntry>, String> {
    struct Raw {
        href: String,
        is_dir: bool,
        size: u64,
        modified: Option<i64>,
    }
    let mut reader = Reader::from_str(xml);
    let mut raws: Vec<Raw> = Vec::new();
    let mut in_response = false;
    let mut cur_tag = String::new();
    // The text of an element comes in pieces: `a &amp; b` is three events.
    let mut text = String::new();
    let mut cur = Raw { href: String::new(), is_dir: false, size: 0, modified: None };

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let local = local_name(e.name().as_ref());
                if local.eq_ignore_ascii_case("response") {
                    in_response = true;
                    cur = Raw { href: String::new(), is_dir: false, size: 0, modified: None };
                } else if in_response {
                    if local.eq_ignore_ascii_case("collection") {
                        cur.is_dir = true;
                    }
                    cur_tag = local;
                    text.clear();
                }
            }
            Ok(Event::Empty(e)) => {
                if in_response && local_name(e.name().as_ref()).eq_ignore_ascii_case("collection") {
                    cur.is_dir = true;
                }
            }
            Ok(Event::Text(t)) if in_response => text.push_str(&t.xml10_content()),
            Ok(Event::CData(t)) if in_response => text.push_str(&t.xml10_content()),
            Ok(Event::GeneralRef(r)) if in_response => text.push_str(&xml_ref(&r)),
            Ok(Event::End(e)) => {
                let txt = text.trim();
                if cur_tag.eq_ignore_ascii_case("href") {
                    cur.href.push_str(txt);
                } else if cur_tag.eq_ignore_ascii_case("getcontentlength") {
                    cur.size = txt.parse().unwrap_or(0);
                } else if cur_tag.eq_ignore_ascii_case("getlastmodified") {
                    cur.modified = crate::parse_http_date(txt);
                }
                text.clear();
                let local = local_name(e.name().as_ref());
                if local.eq_ignore_ascii_case("response") && in_response {
                    in_response = false;
                    raws.push(std::mem::replace(&mut cur, Raw { href: String::new(), is_dir: false, size: 0, modified: None }));
                }
                cur_tag.clear();
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("XML parse error: {e}")),
            _ => {}
        }
    }

    // `self_path` is already decoded (`url_path` of the asked URL); hrefs are
    // decoded here, so scheme/host case, percent escapes and edge slashes do
    // not matter.
    let want = self_path.trim_matches('/').to_string();
    let paths: Vec<String> = raws.iter().map(|r| url_path(&r.href)).collect();
    let exact_self = |i: usize| paths[i] == want;
    let has_exact_self = (0..raws.len()).any(&exact_self);
    // Behind a reverse proxy the server may rewrite the href prefix, so the
    // exact path does not match. The folder itself is still the collection
    // whose path contains every other href (and it need not be the first
    // response).
    let prefix_self = if !has_exact_self && raws.len() > 1 {
        (0..raws.len()).find(|&i| {
            if !raws[i].is_dir || paths[i].is_empty() {
                return false;
            }
            let p = paths[i].as_str();
            raws.iter().enumerate().all(|(j, _)| {
                j == i || {
                    let o = paths[j].as_str();
                    o.is_empty() || o == p || o.strip_prefix(p).is_some_and(|rest| rest.starts_with('/'))
                }
            })
        })
    } else {
        None
    };
    // Last resort: a server that rewrites hrefs and sends a single answer,
    // or whose collection href has a shape we cannot relate to the others.
    // Dropping a leading folder response keeps every file.
    let fallback_self = raws.first().filter(|r| r.is_dir).map(|_| 0);
    let self_ix = prefix_self.or(fallback_self);
    let rel_prefix = rel_path.trim_matches('/');
    let mut entries = Vec::new();
    for (i, r) in raws.into_iter().enumerate() {
        if exact_self(i) || Some(i) == self_ix {
            continue;
        }
        let href = r.href.split(['?', '#']).next().unwrap_or("");
        let path = href.split_once("://").map_or(href, |(_, rest)| {
            rest.split_once('/').map_or("", |(_, path)| path)
        });
        let name = decode_percent(path.trim_end_matches('/').rsplit('/').next().unwrap_or(""));
        if matches!(name.as_str(), "" | "." | "..") || name.contains(['/', '\\', '\0']) {
            continue;
        }
        let child_rel = if rel_prefix.is_empty() { name.clone() } else { format!("{rel_prefix}/{name}") };
        entries.push(RemoteEntry {
            name,
            rel_path: child_rel,
            is_dir: r.is_dir,
            size: if r.is_dir { 0 } else { r.size },
            modified_unix: r.modified,
            remote_id: None,
            thumbnail_url: None,
            parent_id: None,
            media: None,
        });
    }
    Ok(entries)
}

fn local_name(raw: &str) -> String {
    raw.rsplit(':').next().unwrap_or(raw).to_string()
}

pub fn download(p: &CloudProfile, rel_path: &str, dest: &Path, progress: &dyn Progress) -> Result<(), String> {
    let url = full_url(p, rel_path);
    let agent = transfer_agent();
    let mut resp = follow_redirects(&url, |uri| {
        let mut req = agent.get(uri.clone());
        if let Some(auth) = auth_header(p) {
            req = req.header("Authorization", &auth);
        }
        req.call().map_err(|e| dav_error("WebDAV GET error", e))
    })?;
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let (mut out, guard) = crate::ExclusivePart::create(dest)?;
    copy_with(&mut resp.body_mut().as_reader(), &mut out, progress)?;
    guard.keep();
    Ok(())
}

/// Uploads `src` as `name` inside `remote_dir`, streaming the file (a PUT
/// replaces an existing item).
pub fn put(
    p: &CloudProfile,
    src: &Path,
    remote_dir: &str,
    name: &str,
    overwrite: bool,
    progress: &dyn Progress,
) -> Result<(), String> {
    let rel = join_rel(remote_dir, name);
    let url = full_url(p, &rel);
    let mut file = std::fs::File::open(src).map_err(|e| e.to_string())?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    let agent = transfer_agent();
    let sent = std::cell::Cell::new(0);
    // Replaying a PUT must not count already transmitted bytes twice.
    struct Replay<'a> {
        progress: &'a dyn Progress,
        sent: &'a std::cell::Cell<u64>,
        position: std::cell::Cell<u64>,
    }
    impl Progress for Replay<'_> {
        fn cancelled(&self) -> bool { self.progress.cancelled() }
        fn bytes(&self, n: u64) {
            let pos = self.position.get() + n;
            self.position.set(pos);
            if pos > self.sent.get() {
                self.progress.bytes(pos - self.sent.replace(pos));
            }
        }
    }
    follow_redirects(&url, |uri| {
        use std::io::Seek as _;
        file.rewind().map_err(|e| e.to_string())?;
        let replay = Replay { progress, sent: &sent, position: 0.into() };
        let mut reader = ProgressReader::new(&mut file, &replay);
        let mut req = agent.put(uri.clone())
            .header("Content-Type", "application/octet-stream")
            .header("Content-Length", size.to_string());
        if !overwrite {
            req = req.header("If-None-Match", "*");
        }
        if let Some(auth) = auth_header(p) {
            req = req.header("Authorization", &auth);
        }
        req.send(ureq::SendBody::from_reader(&mut reader)).map_err(|e| {
            if progress.cancelled() { CANCELLED.into() } else { dav_error("WebDAV PUT error", e) }
        })
    }).map(|_| ())
}

fn join_rel(dir: &str, name: &str) -> String {
    let dir = dir.trim_matches('/');
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

/// Sends a body-less WebDAV request (`MKCOL`, `MOVE`).
fn dav_call(p: &CloudProfile, method: &str, url: &str, extra: &[(&str, String)]) -> Result<(), String> {
    let agent = dav_agent();
    follow_redirects(url, |uri| {
        let mut builder = ureq::http::Request::builder().method(method).uri(uri.clone());
        if let Some(auth) = auth_header(p) {
            builder = builder.header("Authorization", auth);
        }
        for (k, v) in extra {
            builder = builder.header(*k, v.as_str());
        }
        let req = builder.body(()).map_err(|e| dav_error("WebDAV build error", e))?;
        agent
            .run(req)
            .map_err(|e| dav_error(&format!("WebDAV {method} error"), e))
    }).map(|_| ())
}

/// Creates the collection `name` inside `parent_rel`.
pub fn mkdir(p: &CloudProfile, parent_rel: &str, name: &str) -> Result<(), String> {
    let url = format!("{}/", full_url(p, &join_rel(parent_rel, name)));
    dav_call(p, "MKCOL", &url, &[])
}

/// Renames the item at `rel_path` within its folder (`MOVE`, never replacing).
pub fn rename(p: &CloudProfile, rel_path: &str, new_name: &str) -> Result<(), String> {
    let (parent, _) = crate::split_rel(rel_path);
    move_to(p, rel_path, parent, new_name)
}

/// Server-side `MOVE` of `rel_path` into `dest_dir` as `new_name`; never
/// replaces an existing item (`Overwrite: F`).
pub fn move_to(p: &CloudProfile, rel_path: &str, dest_dir: &str, new_name: &str) -> Result<(), String> {
    let dest = full_url(p, &join_rel(dest_dir, new_name));
    dav_call(p, "MOVE", &full_url(p, rel_path), &[("Destination", dest), ("Overwrite", "F".to_string())])
}

pub fn delete(p: &CloudProfile, rel_path: &str) -> Result<(), String> {
    dav_call(p, "DELETE", &full_url(p, rel_path), &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One-shot HTTP server: returns the request head and body it received.
    fn serve_once(status: &'static str) -> (String, std::thread::JoinHandle<(String, Vec<u8>)>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            let (head, mut body) = loop {
                let n = sock.read(&mut buf).unwrap();
                data.extend_from_slice(&buf[..n]);
                if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    break (String::from_utf8_lossy(&data[..i]).to_string(), data[i + 4..].to_vec());
                }
            };
            let len: usize = head
                .lines()
                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                .unwrap_or(0);
            while body.len() < len {
                let n = sock.read(&mut buf).unwrap();
                body.extend_from_slice(&buf[..n]);
            }
            sock.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
            (head, body)
        });
        (url, h)
    }

    fn mock_profile(url: &str) -> CloudProfile {
        CloudProfile {
            id: "t".into(),
            name: "t".into(),
            kind: CloudKind::WebDav,
            endpoint: url.into(),
            username: "u".into(),
            secret: "s".into(),
            root_path: "root".into(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        }
    }

    #[test]
    fn redirects_stay_on_the_same_authority_without_downgrade() {
        let url = "https://dav.example/root/a";
        let from = url.parse().unwrap();
        for bad in ["http://dav.example/b", "https://other.example/b", "//other.example/b",
                    "https://dav.example:444/b", "https://dav.example@other.example/b"] {
            assert!(redirect_target(&from, bad).is_none(), "{bad}");
        }
        for good in ["https://dav.example/root/b", "/root/b", "b"] {
            assert_eq!(redirect_target(&from, good).unwrap(), "https://dav.example/root/b");
        }
        assert_eq!(redirect_target(&"http://dav.example/a".parse().unwrap(), url).unwrap(), from);
    }

    #[test]
    fn follows_at_most_five_same_host_redirects() {
        for redirects in [5, 6] {
            let mut requests = 0;
            let response = follow_redirects("https://dav.example/0", |uri| {
                assert_eq!(uri.path(), format!("/{requests}"));
                requests += 1;
                let mut builder = Response::builder();
                if requests <= redirects {
                    builder = builder.status(307).header("Location", format!("/{requests}"));
                }
                Ok(builder.body(ureq::Body::builder().data(Vec::new())).unwrap())
            });
            assert_eq!(requests, 6);
            assert_eq!(response.is_ok(), redirects == 5);
        }
    }

    #[test]
    fn agents_return_redirects_for_validation() {
        for agent in [dav_agent(), transfer_agent()] {
            let (url, server) = serve_once("307 Temporary Redirect\r\nLocation: //other.example/");
            let err = follow_redirects(&url, |uri| {
                agent.get(uri.clone()).call().map_err(|e| e.to_string())
            }).unwrap_err();
            assert_eq!(err, "WebDAV: небезопасный или некорректный редирект");
            server.join().unwrap();
        }
    }

    #[test]
    fn rejects_invalid_decoded_names() {
        let mut xml = String::from("<multistatus>");
        for href in ["", "/", "/dav/.", "/dav/%2e%2E", "/dav/a%2Fb", "/dav/a%5Cb",
                     "/dav/a%00b", "/dav/a\\b", "/dav/ok%23x?query=/ignored"] {
            xml.push_str(&format!("<response><href>{href}</href></response>"));
        }
        xml.push_str("</multistatus>");
        let entries = parse_multistatus(&xml, "", "dav").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "ok#x");
    }

    #[test]
    fn put_streams_the_file_with_its_length() {
        let (url, server) = serve_once("201 Created");
        let dir = std::env::temp_dir().join(format!("folderfox-dav-put-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("a.bin");
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        struct Count(std::cell::Cell<u64>);
        impl Progress for Count {
            fn bytes(&self, n: u64) {
                self.0.set(self.0.get() + n);
            }
        }
        let count = Count(Default::default());
        put(&mock_profile(&url), &src, "d", "b c.bin", false, &count).unwrap();
        let (head, body) = server.join().unwrap();
        assert!(head.starts_with("PUT /root/d/b%20c.bin "), "{head}");
        assert!(head.to_ascii_lowercase().contains("content-length: 300000"));
        assert!(!head.to_ascii_lowercase().contains("transfer-encoding"));
        assert!(head.to_ascii_lowercase().contains("authorization: basic"));
        assert!(head.to_ascii_lowercase().contains("if-none-match: *"), "no silent overwrite: {head}");
        assert_eq!(body, data);
        assert_eq!(count.0.get(), 300_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mkdir_and_rename_send_the_right_verbs() {
        let (url, server) = serve_once("201 Created");
        mkdir(&mock_profile(&url), "a", "new dir").unwrap();
        let (head, _) = server.join().unwrap();
        assert!(head.starts_with("MKCOL /root/a/new%20dir/ "), "{head}");
        let (url, server) = serve_once("201 Created");
        rename(&mock_profile(&url), "a/old.txt", "n.txt").unwrap();
        let (head, _) = server.join().unwrap();
        assert!(head.starts_with("MOVE /root/a/old.txt "), "{head}");
        assert!(head.contains("/root/a/n.txt"), "{head}");
        assert!(head.to_ascii_lowercase().contains("overwrite: f"), "{head}");
    }

    #[test]
    fn percent_decoding_never_panics_on_bytes() {
        assert_eq!(decode_percent("a%20b%D1%84"), "a bф");
        assert_eq!(decode_percent("%aé"), "%aé");
        assert_eq!(decode_percent("100%"), "100%");
        assert_eq!(decode_percent("%4"), "%4");
        assert_eq!(decode_percent("%zz%41"), "%zzA");
    }

    #[test]
    fn the_folder_itself_is_found_by_href_not_by_position() {
        // The folder answer comes last: the first response is a real file.
        let xml = r#"<d:multistatus xmlns:d="DAV:">
          <d:response><d:href>/dav/x/first.txt</d:href><d:propstat><d:prop><d:getcontentlength>3</d:getcontentlength></d:prop></d:propstat></d:response>
          <d:response><d:href>/dav/x/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
          <d:response><d:href>https://h.example/dav/x/sub%20dir/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
          </d:multistatus>"#;
        let items = parse_multistatus(xml, "x", "dav/x").unwrap();
        let names: Vec<&str> = items.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["first.txt", "sub dir"]);
        assert_eq!(url_path("https://h.example/dav/x/sub%20dir/?a=1"), "dav/x/sub dir");
        // A server that rewrites hrefs: a leading folder is still dropped, a leading file is kept.
        let rewritten = r#"<d:multistatus xmlns:d="DAV:">
          <d:response><d:href>/other/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
          <d:response><d:href>/other/a.txt</d:href><d:propstat><d:prop/></d:propstat></d:response></d:multistatus>"#;
        assert_eq!(parse_multistatus(rewritten, "", "dav/x").unwrap().len(), 1);
    }

    #[test]
    fn names_with_entities_stay_whole() {
        let xml = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/dav/Q&amp;A%20&#39;24.txt</d:href><d:propstat><d:prop><d:getcontentlength> 7 </d:getcontentlength></d:prop></d:propstat></d:response></d:multistatus>"#;
        let items = parse_multistatus(xml, "", "dav").unwrap();
        assert_eq!((items[0].name.as_str(), items[0].size), ("Q&A '24.txt", 7));
    }

    #[test]
    fn parses_modified_and_builds_urls() {
        let xml = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/dav/</d:href></d:response>
          <d:response><d:href>/dav/a%20b.txt</d:href><d:propstat><d:prop><d:getcontentlength>5</d:getcontentlength>
          <d:getlastmodified>Wed, 01 May 2024 12:34:56 GMT</d:getlastmodified></d:prop></d:propstat></d:response></d:multistatus>"#;
        let items = parse_multistatus(xml, "x", "dav").unwrap();
        assert_eq!(items[0].modified_unix, Some(1714566896));
        assert_eq!(items[0].rel_path, "x/a b.txt");
        assert_eq!(join_rel("/a/", "b"), "a/b");
        assert_eq!(join_rel("", "b"), "b");
    }

    #[test]
    fn parses_nextcloud_multistatus_xml() {
        let xml = r#"<?xml version="1.0"?>
        <d:multistatus xmlns:d="DAV:">
          <d:response>
            <d:href>/remote.php/dav/files/alex/</d:href>
            <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
          </d:response>
          <d:response>
            <d:href>/remote.php/dav/files/alex/Photos/</d:href>
            <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
          </d:response>
          <d:response>
            <d:href>/remote.php/dav/files/alex/hello%20world.txt</d:href>
            <d:propstat><d:prop><d:resourcetype/><d:getcontentlength>1234</d:getcontentlength></d:prop></d:propstat>
          </d:response>
        </d:multistatus>"#;
        let items = parse_multistatus(xml, "", "remote.php/dav/files/alex").unwrap();
        assert_eq!(items.len(), 2);
        assert!(items[0].is_dir && items[0].name == "Photos");
        assert!(!items[1].is_dir && items[1].name == "hello world.txt" && items[1].size == 1234);
    }

    #[test]
    fn self_entry_stays_out_with_trailing_slash_and_percent_encoding() {
        let xml = r#"<d:multistatus xmlns:d="DAV:">
          <d:response><d:href>HTTPS://Example.COM/dav/a%20b/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
          <d:response><d:href>/dav/a%20b/one.txt</d:href><d:propstat><d:prop><d:getcontentlength>1</d:getcontentlength></d:prop></d:propstat></d:response>
          <d:response><d:href>/dav/a%20b</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
        </d:multistatus>"#;
        let items = parse_multistatus(xml, "a b", "dav/a b").unwrap();
        let names: Vec<&str> = items.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["one.txt"]);
    }

    #[test]
    fn self_entry_stays_out_behind_a_rewritten_prefix() {
        // The proxy rewrote the href prefix and the folder answer is not first.
        let xml = r#"<d:multistatus xmlns:d="DAV:">
          <d:response><d:href>/proxy/team/x/one.txt</d:href><d:propstat><d:prop><d:getcontentlength>1</d:getcontentlength></d:prop></d:propstat></d:response>
          <d:response><d:href>/proxy/team/x/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
          <d:response><d:href>/proxy/team/x/sub%20dir/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
        </d:multistatus>"#;
        let items = parse_multistatus(xml, "x", "dav/x").unwrap();
        let names: Vec<&str> = items.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["one.txt", "sub dir"]);
        // A proxy that strips a prefix instead of adding one.
        let stripped = r#"<d:multistatus xmlns:d="DAV:">
          <d:response><d:href>/x/one.txt</d:href><d:propstat><d:prop><d:getcontentlength>1</d:getcontentlength></d:prop></d:propstat></d:response>
          <d:response><d:href>/x/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
        </d:multistatus>"#;
        let items = parse_multistatus(stripped, "x", "dav/x").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "one.txt");
    }

    #[test]
    fn credentials_in_urls_are_redacted_from_messages() {
        assert_eq!(
            redact_url_credentials("WebDAV PROPFIND error: https://alice:s3cret@dav.example/path?x=1 failed"),
            "WebDAV PROPFIND error: https://***@dav.example/path?x=1 failed"
        );
        assert_eq!(
            redact_url_credentials("http://user@host/a and https://u:p@h:8443/b"),
            "http://***@host/a and https://***@h:8443/b"
        );
        let plain = "WebDAV GET error: https://dav.example/a b";
        assert_eq!(redact_url_credentials(plain), plain);
        let err = dav_error("WebDAV PUT error", "PUT https://user:pass@dav.example/f: 500");
        assert!(!err.contains("user") && !err.contains("pass"), "{err}");
        assert!(err.contains("https://***@dav.example/f"), "{err}");
        // Multi-byte characters around the authority must not panic or leak.
        assert_eq!(
            redact_url_credentials("https://юзер:пароль@dav.example/путь?ключ=1"),
            "https://***@dav.example/путь?ключ=1"
        );
        assert_eq!(redact_url_credentials("https://dav.example/путь"), "https://dav.example/путь");
    }

    #[test]
    fn path_and_url_normalization_edges() {
        let mut p = mock_profile("https://cloud.example.com/");
        p.kind = CloudKind::Nextcloud;
        p.username = "bob smith".into();
        p.root_path = "/Photos/2026/".into();
        assert_eq!(base_url(&p), "https://cloud.example.com/remote.php/dav/files/bob%20smith");
        assert_eq!(
            full_url(&p, "/a b/ф/#x?"),
            "https://cloud.example.com/remote.php/dav/files/bob%20smith/Photos/2026/a%20b/%D1%84/%23x%3F"
        );
        // Endpoints already pointing at the DAV root are not expanded again.
        let mut dav = mock_profile("https://nc.example/remote.php/dav/files/u/");
        dav.kind = CloudKind::Nextcloud;
        dav.root_path.clear();
        assert_eq!(full_url(&dav, ""), "https://nc.example/remote.php/dav/files/u");
        let plain = mock_profile("https://dav.example/");
        assert_eq!(full_url(&plain, "///"), "https://dav.example/root");
        assert_eq!(full_url(&plain, "/a//b/"), "https://dav.example/root/a/b");
        assert_eq!(decode_percent("%"), "%");
        assert_eq!(decode_percent("%4"), "%4");
        assert_eq!(decode_percent("%C3%28"), "�(");
        assert_eq!(decode_percent("%FF"), "�");
        assert_eq!(decode_percent("%00"), "\0");
        assert_eq!(url_path("https://h.example/path%20x/?q=1#f"), "path x");
        assert_eq!(url_path("/foo/bar/"), "foo/bar");
        assert_eq!(url_path(""), "");
    }

    #[test]
    fn multistatus_empty_truncated_and_special_names() {
        assert!(parse_multistatus("", "", "dav").unwrap().is_empty());
        assert!(parse_multistatus("<multistatus><response></multistatus>", "", "dav").is_err());
        let xml = r#"<d:multistatus xmlns:d="DAV:">
          <d:response><d:href>/dav/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
          <d:response><d:href>/dav/%D1%84%20%C2%A0.txt</d:href><d:propstat><d:prop>
            <d:getcontentlength>999999999999999999999999</d:getcontentlength>
            <d:getlastmodified>not a date</d:getlastmodified>
          </d:prop></d:propstat></d:response>
          <d:response><d:href>/dav/100%25.txt?a=1#frag</d:href><d:propstat><d:prop><d:getcontentlength>-5</d:getcontentlength></d:prop></d:propstat></d:response>
          <d:response><d:href>https://h.example</d:href></d:response>
          <d:response><d:href>/dav/.</d:href></d:response>
          <d:response><d:href>/dav/..%2Fevil</d:href></d:response>
          <d:response><d:href>/dav/a%5Cb</d:href></d:response>
        </d:multistatus>"#;
        let items = parse_multistatus(xml, "/dir/", "dav").unwrap();
        let names: Vec<&str> = items.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["ф \u{a0}.txt", "100%.txt"]);
        assert_eq!(items[0].rel_path, "dir/ф \u{a0}.txt");
        assert_eq!(items[0].size, 0, "overflowing size falls back to zero");
        assert_eq!(items[0].modified_unix, None);
        assert_eq!(items[1].size, 0, "negative size falls back to zero");
    }
}
