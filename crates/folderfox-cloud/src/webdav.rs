//! WebDAV client supporting Nextcloud, OwnCloud, Cloudreve WebDAV, and generic
//! WebDAV servers (`PROPFIND`, `GET`, `PUT`, `MKCOL`, `DELETE`).

use std::path::Path;

use base64::Engine as _;
use ureq::http::{Response, Uri};
use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{CANCELLED, CloudKind, CloudProfile, Progress, ProgressReader, RemoteEntry, copy_with, pct_encode};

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
fn dav_agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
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
    })
}

/// Short-timeout agent for best-effort temporary file cleanup so cancelling
/// a transfer does not stall behind a hung server for 60 seconds.
fn cleanup_agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
        crate::ensure_tls_provider();
        let short = std::time::Duration::from_secs(5);
        ureq::Agent::config_builder()
            .max_redirects(0)
            .allow_non_standard_methods(true)
            .timeout_connect(Some(short))
            .timeout_send_request(Some(short))
            .timeout_recv_response(Some(short))
            .timeout_global(Some(short))
            .build()
            .into()
    })
}

/// Aligns a WebDAV `Destination` URL with the active post-redirect request
/// scheme, authority (without userinfo), and any redirected path prefix
/// (handling same-folder, sibling-folder, and root redirects alike).
fn destination_for_uri(orig_src_url: &str, active_src_uri: &Uri, orig_dest_url: &str) -> String {
    let Ok(dest_uri) = orig_dest_url.parse::<Uri>() else {
        return orig_dest_url.to_string();
    };
    let scheme = active_src_uri
        .scheme_str()
        .or_else(|| dest_uri.scheme_str())
        .unwrap_or("https");
    let raw_auth = active_src_uri
        .authority()
        .or_else(|| dest_uri.authority())
        .map(|a| a.as_str())
        .unwrap_or("");
    let authority = raw_auth.rsplit_once('@').map_or(raw_auth, |(_, host)| host);
    let mut dest_path = dest_uri.path().to_string();
    if let Ok(orig_src_uri) = orig_src_url.parse::<Uri>()
        && orig_src_uri.path() != active_src_uri.path()
    {
        fn segs(p: &str) -> Vec<&str> {
            p.split('/').filter(|s| !s.is_empty()).collect()
        }
        let orig_s = segs(orig_src_uri.path());
        let active_s = segs(active_src_uri.path());
        let common = orig_s
            .iter()
            .rev()
            .zip(active_s.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        if common > 0 {
            let old_prefix = &orig_s[..orig_s.len() - common];
            let new_prefix = &active_s[..active_s.len() - common];
            let dest_s = segs(&dest_path);
            if dest_s.starts_with(old_prefix) {
                let trailing_slash = dest_path.ends_with('/') && dest_path.len() > 1;
                let mut rebased: Vec<&str> = Vec::with_capacity(new_prefix.len() + dest_s.len() - old_prefix.len());
                rebased.extend_from_slice(new_prefix);
                rebased.extend_from_slice(&dest_s[old_prefix.len()..]);
                dest_path = if rebased.is_empty() {
                    "/".to_string()
                } else if trailing_slash {
                    format!("/{}/", rebased.join("/"))
                } else {
                    format!("/{}", rebased.join("/"))
                };
            }
        }
    }
    let query = dest_uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    if authority.is_empty() {
        orig_dest_url.to_string()
    } else {
        format!("{scheme}://{authority}{dest_path}{query}")
    }
}

/// Validates a `207 Multi-Status` XML body from a WebDAV `MOVE`: fails unless
/// at least one `<status>` is present and every `<status>` is a `2xx` code.
fn check_multistatus_ok(xml: &[u8]) -> Result<(), String> {
    let text_xml = String::from_utf8_lossy(xml);
    let mut reader = Reader::from_str(&text_xml);
    let mut in_status = false;
    let mut status_text = String::new();
    let mut count = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                if local_name(e.name().as_ref()).eq_ignore_ascii_case("status") {
                    in_status = true;
                    status_text.clear();
                }
            }
            Ok(Event::Empty(e)) => {
                if local_name(e.name().as_ref()).eq_ignore_ascii_case("status") {
                    return Err("WebDAV MOVE multi-status error: empty status".into());
                }
            }
            Ok(Event::Text(t)) if in_status => status_text.push_str(&t.xml10_content()),
            Ok(Event::CData(t)) if in_status => status_text.push_str(&t.xml10_content()),
            Ok(Event::End(e)) => {
                if local_name(e.name().as_ref()).eq_ignore_ascii_case("status") && in_status {
                    in_status = false;
                    let code = status_text
                        .split_whitespace()
                        .nth(1)
                        .and_then(|c| c.parse::<u16>().ok());
                    count += 1;
                    if !code.is_some_and(|c| (200..300).contains(&c)) {
                        return Err(format!("WebDAV MOVE multi-status error: {}", status_text.trim()));
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("WebDAV MOVE multi-status parse error: {e}")),
            _ => {}
        }
    }
    if count == 0 {
        return Err("WebDAV MOVE multi-status had no status entries".into());
    }
    Ok(())
}

fn delete_temp_best_effort(p: &CloudProfile, tmp_rel: &str) {
    let url = full_url(p, tmp_rel);
    let agent = cleanup_agent();
    let _ = follow_redirects(&url, |uri| {
        let mut builder = ureq::http::Request::builder().method("DELETE").uri(uri.clone());
        if let Some(auth) = auth_header(p) {
            builder = builder.header("Authorization", auth);
        }
        let req = builder.body(()).map_err(|e| dav_error("WebDAV build error", e))?;
        agent.run(req).map_err(|e| dav_error("WebDAV DELETE error", e))
    });
}

/// Agent for file bodies: no overall deadline (large files), only per-phase
/// and per-read/write idle timeouts, so a dead server fails cleanly while an
/// active transfer keeps streaming.
fn transfer_agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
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
    })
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
        format!("{ep}/remote.php/dav/files/{}", pct_encode(&p.username))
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
        url.push_str(&pct_encode(part));
    }
    url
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

/// Uploads `src` as `name` inside `remote_dir`, streaming the file.
///
/// With `overwrite == false` the target is created with `If-None-Match: *`.
/// With `overwrite == true` the body is first uploaded to a hidden temporary
/// name and then moved onto the target with `MOVE`/`Overwrite: T`, so a failed
/// or cancelled upload leaves the original remote file untouched. Servers
/// that refuse `MOVE` (405/501) fall back to a direct overwriting `PUT`.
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
    let mut upload = |target_url: &str, reject_existing: bool, progress: &dyn Progress| -> Result<(), (Option<u16>, String)> {
        let status = std::cell::Cell::new(None);
        let res = follow_redirects(target_url, |uri| {
            use std::io::Seek as _;
            file.rewind().map_err(|e| e.to_string())?;
            let replay = Replay { progress, sent: &sent, position: 0.into() };
            let mut reader = ProgressReader::new(&mut file, &replay);
            let mut req = agent.put(uri.clone())
                .header("Content-Type", "application/octet-stream")
                .header("Content-Length", size.to_string());
            if reject_existing {
                req = req.header("If-None-Match", "*");
            }
            if let Some(auth) = auth_header(p) {
                req = req.header("Authorization", &auth);
            }
            req.send(ureq::SendBody::from_reader(&mut reader)).map_err(|e| {
                if let ureq::Error::StatusCode(code) = &e {
                    status.set(Some(*code));
                }
                if progress.cancelled() { CANCELLED.into() } else { dav_error("WebDAV PUT error", e) }
            })
        });
        match res {
            Ok(_) => Ok(()),
            Err(e) => Err((status.get(), e)),
        }
    };
    if !overwrite {
        return upload(&url, true, progress).map_err(|(_, e)| e);
    }
    // Stage under a hidden temporary name; never touch `rel` before the MOVE.
    // On HTTP 412 (Precondition Failed) the temp name already existed on the
    // server — never delete an object we did not create; pick a fresh token.
    let mut staged: Option<(String, String)> = None;
    for attempt in 0..3 {
        let tmp_name = format!(".folderfox-{}.part", crate::unique_temp_token());
        let tmp_rel = join_rel(remote_dir, &tmp_name);
        let tmp_url = full_url(p, &tmp_rel);
        match upload(&tmp_url, true, progress) {
            Ok(()) => {
                staged = Some((tmp_rel, tmp_url));
                break;
            }
            Err((Some(412), e)) => {
                if attempt == 2 {
                    return Err(e);
                }
                continue;
            }
            Err((_, e)) => {
                delete_temp_best_effort(p, &tmp_rel);
                return Err(e);
            }
        }
    }
    let Some((tmp_rel, tmp_url)) = staged else {
        return Err("WebDAV PUT failed to allocate temporary file".into());
    };
    if progress.cancelled() {
        delete_temp_best_effort(p, &tmp_rel);
        return Err(CANCELLED.into());
    }
    match dav_move_status(p, &tmp_url, &url, "T") {
        Ok(()) => Ok(()),
        Err((Some(405), _)) | Err((Some(501), _)) => {
            delete_temp_best_effort(p, &tmp_rel);
            if progress.cancelled() {
                return Err(CANCELLED.into());
            }
            upload(&url, false, progress).map_err(|(_, e)| e)
        }
        Err((_, e)) => {
            delete_temp_best_effort(p, &tmp_rel);
            Err(e)
        }
    }
}

fn join_rel(dir: &str, name: &str) -> String {
    let dir = dir.trim_matches('/');
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

/// Sends a WebDAV `MOVE` whose `Destination` header tracks the post-redirect
/// scheme/authority/path prefix (without userinfo) and validates `207 Multi-Status`.
fn dav_move_status(
    p: &CloudProfile,
    src_url: &str,
    dest_url: &str,
    overwrite: &str,
) -> Result<(), (Option<u16>, String)> {
    let agent = dav_agent();
    let status = std::cell::Cell::new(None);
    let result = follow_redirects(src_url, |uri| {
        let dest = destination_for_uri(src_url, uri, dest_url);
        let mut builder = ureq::http::Request::builder()
            .method("MOVE")
            .uri(uri.clone())
            .header("Destination", dest)
            .header("Overwrite", overwrite);
        if let Some(auth) = auth_header(p) {
            builder = builder.header("Authorization", auth);
        }
        let req = builder.body(()).map_err(|e| dav_error("WebDAV build error", e))?;
        agent.run(req).map_err(|e| {
            if let ureq::Error::StatusCode(code) = &e {
                status.set(Some(*code));
            }
            dav_error("WebDAV MOVE error", e)
        })
    });
    match result {
        Ok(mut resp) => {
            let code = resp.status().as_u16();
            if code == 207 {
                use std::io::Read as _;
                const MAX_MULTISTATUS_BYTES: usize = 64 * 1024;
                let mut body = Vec::new();
                resp.body_mut()
                    .as_reader()
                    .take((MAX_MULTISTATUS_BYTES + 1) as u64)
                    .read_to_end(&mut body)
                    .map_err(|e| (Some(207), format!("WebDAV MOVE multi-status read error: {e}")))?;
                if body.len() > MAX_MULTISTATUS_BYTES {
                    return Err((Some(207), "WebDAV MOVE multi-status response too large".into()));
                }
                check_multistatus_ok(&body).map_err(|e| (Some(207), e))
            } else {
                Ok(())
            }
        }
        Err(e) => Err((status.get(), e)),
    }
}

/// Sends a body-less WebDAV request and reports the HTTP status code on
/// status errors (other failures carry `None`).
fn dav_call_status(
    p: &CloudProfile,
    method: &str,
    url: &str,
    extra: &[(&str, String)],
) -> Result<(), (Option<u16>, String)> {
    let agent = dav_agent();
    let status = std::cell::Cell::new(None);
    let result = follow_redirects(url, |uri| {
        let mut builder = ureq::http::Request::builder().method(method).uri(uri.clone());
        if let Some(auth) = auth_header(p) {
            builder = builder.header("Authorization", auth);
        }
        for (k, v) in extra {
            builder = builder.header(*k, v.as_str());
        }
        let req = builder.body(()).map_err(|e| dav_error("WebDAV build error", e))?;
        agent.run(req).map_err(|e| {
            if let ureq::Error::StatusCode(code) = &e {
                status.set(Some(*code));
            }
            dav_error(&format!("WebDAV {method} error"), e)
        })
    });
    match result {
        Ok(_) => Ok(()),
        Err(e) => Err((status.get(), e)),
    }
}

/// Sends a body-less WebDAV request (`MKCOL`, `DELETE`).
fn dav_call(p: &CloudProfile, method: &str, url: &str, extra: &[(&str, String)]) -> Result<(), String> {
    dav_call_status(p, method, url, extra).map_err(|(_, e)| e)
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
    dav_move_status(p, &full_url(p, rel_path), &dest, "F").map_err(|(_, e)| e)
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

    fn read_request(sock: &mut std::net::TcpStream) -> (String, Vec<u8>) {
        use std::io::Read as _;
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        let head_end = loop {
            let n = sock.read(&mut buf).unwrap();
            assert!(n > 0, "unexpected EOF while reading request head");
            data.extend_from_slice(&buf[..n]);
            if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
        };
        let head = String::from_utf8_lossy(&data[..head_end]).to_string();
        let mut body = data[head_end + 4..].to_vec();
        let len: usize = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse().ok())
            })
            .unwrap_or(0);
        while body.len() < len {
            let n = sock.read(&mut buf).unwrap();
            assert!(n > 0, "unexpected EOF while reading request body");
            body.extend_from_slice(&buf[..n]);
        }
        body.truncate(len);
        (head, body)
    }

    /// Handles a fixed sequence of requests, answering each with `statuses[i]`.
    fn serve_script(statuses: Vec<&'static str>) -> (String, std::thread::JoinHandle<Vec<(String, Vec<u8>)>>) {
        use std::io::Write as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let mut reqs = Vec::new();
            for status in statuses {
                let (mut sock, _) = listener.accept().unwrap();
                let (head, body) = read_request(&mut sock);
                sock.write_all(
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                )
                .unwrap();
                reqs.push((head, body));
            }
            reqs
        });
        (url, h)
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
    fn agents_are_reused_per_role() {
        assert!(std::ptr::eq(dav_agent(), dav_agent()));
        assert!(std::ptr::eq(cleanup_agent(), cleanup_agent()));
        assert!(std::ptr::eq(transfer_agent(), transfer_agent()));
        assert!(!std::ptr::eq(dav_agent(), cleanup_agent()));
        assert!(!std::ptr::eq(dav_agent(), transfer_agent()));
        assert!(!std::ptr::eq(cleanup_agent(), transfer_agent()));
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
    fn staged_overwrite_puts_to_temp_then_moves() {
        let dir = std::env::temp_dir().join(format!("folderfox-dav-staged-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("readme.txt");
        std::fs::write(&src, b"new content").unwrap();
        let (url, server) = serve_script(vec!["201 Created", "201 Created"]);
        put(&mock_profile(&url), &src, "d", "readme.txt", true, &crate::NoProgress).unwrap();
        let reqs = server.join().unwrap();
        assert_eq!(reqs.len(), 2, "{reqs:?}");
        let (head0, body0) = &reqs[0];
        assert!(head0.starts_with("PUT /root/d/.folderfox-"), "{head0}");
        assert!(head0.contains(".part "), "{head0}");
        assert!(head0.to_ascii_lowercase().contains("if-none-match: *"), "{head0}");
        assert_eq!(body0, b"new content");
        let put_path = head0.split_whitespace().nth(1).unwrap();
        let (head1, body1) = &reqs[1];
        assert!(head1.starts_with("MOVE /root/d/.folderfox-"), "{head1}");
        assert_eq!(head1.split_whitespace().nth(1).unwrap(), put_path);
        assert!(head1.to_ascii_lowercase().contains("overwrite: t"), "{head1}");
        assert!(
            head1.to_ascii_lowercase().contains(&format!("destination: {url}/root/d/readme.txt").to_ascii_lowercase()),
            "{head1}"
        );
        assert!(body1.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_move_deletes_temp_and_keeps_original() {
        let dir = std::env::temp_dir().join(format!("folderfox-dav-move-fail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("readme.txt");
        std::fs::write(&src, b"new content").unwrap();
        let (url, server) = serve_script(vec!["201 Created", "500 Internal Server Error", "204 No Content"]);
        let err = put(&mock_profile(&url), &src, "d", "readme.txt", true, &crate::NoProgress).unwrap_err();
        assert!(err.contains("MOVE"), "{err}");
        let reqs = server.join().unwrap();
        assert_eq!(reqs.len(), 3, "{reqs:?}");
        let temp_path = reqs[0].0.split_whitespace().nth(1).unwrap();
        assert!(reqs[2].0.starts_with(&format!("DELETE {temp_path} ")), "{}", reqs[2].0);
        // The original file was never written: only the staged temp got a PUT.
        assert!(reqs.iter().all(|(h, _)| !h.starts_with("PUT /root/d/readme.txt")), "{reqs:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_not_allowed_falls_back_to_direct_put() {
        let dir = std::env::temp_dir().join(format!("folderfox-dav-move-405-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("readme.txt");
        std::fs::write(&src, b"new content").unwrap();
        let (url, server) = serve_script(vec![
            "201 Created",
            "405 Method Not Allowed",
            "204 No Content",
            "201 Created",
        ]);
        put(&mock_profile(&url), &src, "d", "readme.txt", true, &crate::NoProgress).unwrap();
        let reqs = server.join().unwrap();
        assert_eq!(reqs.len(), 4, "{reqs:?}");
        let temp_path = reqs[0].0.split_whitespace().nth(1).unwrap();
        assert!(reqs[1].0.starts_with(&format!("MOVE {temp_path} ")), "{}", reqs[1].0);
        assert!(reqs[2].0.starts_with(&format!("DELETE {temp_path} ")), "{}", reqs[2].0);
        let (head3, body3) = &reqs[3];
        assert!(head3.starts_with("PUT /root/d/readme.txt "), "{head3}");
        assert!(!head3.to_ascii_lowercase().contains("if-none-match"), "{head3}");
        assert_eq!(body3, b"new content");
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

    #[test]
    fn destination_for_uri_tracks_redirect_prefix_and_strips_userinfo() {
        let active: Uri = "https://dav.example.com/v2/dav/.folderfox-tmp.part".parse().unwrap();
        let dest = destination_for_uri(
            "http://user:secret@dav.example.com/dav/.folderfox-tmp.part",
            &active,
            "http://user:secret@dav.example.com/dav/report.txt",
        );
        assert_eq!(dest, "https://dav.example.com/v2/dav/report.txt");

        // Sibling directory move under a redirected mount prefix.
        let active_sib: Uri = "https://dav.example.com/v2/dav/a/file.txt".parse().unwrap();
        let dest_sib = destination_for_uri(
            "http://dav.example.com/dav/a/file.txt",
            &active_sib,
            "http://dav.example.com/dav/b/file.txt",
        );
        assert_eq!(dest_sib, "https://dav.example.com/v2/dav/b/file.txt");

        // Move from root under a redirected mount prefix.
        let active_root: Uri = "https://dav.example.com/v2/tmp.part".parse().unwrap();
        let dest_root = destination_for_uri(
            "http://dav.example.com/tmp.part",
            &active_root,
            "http://dav.example.com/target.txt",
        );
        assert_eq!(dest_root, "https://dav.example.com/v2/target.txt");
    }

    #[test]
    fn multistatus_move_checks_embedded_status_codes() {
        let ok_xml = br#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/dav/a</d:href><d:status>HTTP/1.1 201 Created</d:status></d:response></d:multistatus>"#;
        assert!(check_multistatus_ok(ok_xml).is_ok());
        let partial_err = br#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/dav/a</d:href><d:status>HTTP/1.1 403 Forbidden</d:status></d:response></d:multistatus>"#;
        assert!(check_multistatus_ok(partial_err).is_err());
        let empty_status = br#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/dav/a</d:href><d:status>HTTP/1.1 200 OK</d:status><d:status/></d:response></d:multistatus>"#;
        assert!(check_multistatus_ok(empty_status).is_err());
        assert!(check_multistatus_ok(br#"<d:multistatus xmlns:d="DAV:"/>"#).is_err());
    }

    #[test]
    fn put_overwrite_412_retries_without_deleting_foreign_temp() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let mut methods = Vec::new();
            for step in 0..3 {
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
                let first_line = head.lines().next().unwrap_or("").to_string();
                methods.push(first_line);
                let resp = match step {
                    0 => "HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    1 => "HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    _ => "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                };
                sock.write_all(resp.as_bytes()).unwrap();
            }
            methods
        });
        let dir = std::env::temp_dir().join(format!("ff-dav-412-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("file.bin");
        std::fs::write(&src, b"payload").unwrap();
        let prof = CloudProfile {
            id: "dav".into(),
            name: "dav".into(),
            kind: CloudKind::WebDav,
            endpoint: url,
            username: String::new(),
            secret: String::new(),
            root_path: "/dav".into(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        };
        struct NoProg;
        impl Progress for NoProg {
            fn cancelled(&self) -> bool { false }
            fn bytes(&self, _: u64) {}
        }
        put(&prof, &src, "", "target.bin", true, &NoProg).unwrap();
        let methods = h.join().unwrap();
        assert_eq!(methods.len(), 3);
        assert!(methods[0].starts_with("PUT "));
        assert!(methods[1].starts_with("PUT "), "must retry PUT directly without DELETE on 412: {methods:?}");
        assert!(methods[2].starts_with("MOVE "));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
