//! S3-compatible storage (Amazon S3, MinIO, Cloudflare R2, Backblaze B2, ...).
//!
//! Account fields: `endpoint` = server address, with or without a bucket and
//! a folder behind it; `username` / `secret` = access key and secret key;
//! `root_path` = bucket and folder. Without a bucket the buckets are the top
//! folders. Requests are path-style and signed with Signature Version 4; the
//! region comes from the address or from the server's answer.
//!
//! Folders do not exist in S3: they are prefixes, an empty one is kept by an
//! object whose name ends with "/".

use std::collections::HashMap;
use std::io::Read as _;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{KeyInit as _, Mac as _};
use quick_xml::Reader;
use quick_xml::events::Event;
use sha2::Digest as _;

use crate::{CANCELLED, CloudProfile, Progress, ProgressReader, RemoteEntry, UNSUPPORTED, copy_with, parse_rfc3339, pct_encode, with_scheme};

const UNSIGNED: &str = "UNSIGNED-PAYLOAD";
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
/// Larger files go up in parts.
const MULTIPART_FROM: u64 = if cfg!(test) { 1 << 20 } else { 64 << 20 };
const PART: u64 = if cfg!(test) { 1 << 20 } else { 16 << 20 };
const MAX_PARTS: u64 = 10_000;
/// The server copies no larger object in one go.
const MAX_COPY: u64 = 5 << 30;
/// A page has up to 1000 keys.
const MAX_PAGES: usize = 20_000;
const PARALLEL: usize = 8;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn mac(key: &[u8], text: &str) -> Vec<u8> {
    let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(key).expect("any key length");
    m.update(text.as_bytes());
    m.finalize().into_bytes().to_vec()
}

/// `20130524T000000Z`.
fn timestamp(unix: u64) -> String {
    let (days, secs) = ((unix / 86400) as i64, unix % 86400);
    // Civil from days (Howard Hinnant).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z", secs / 3600, secs / 60 % 60, secs % 60)
}

/// Encodes a key for a path: every segment, the slashes stay.
fn encode_key(key: &str) -> String {
    key.split('/').map(pct_encode).collect::<Vec<_>>().join("/")
}

/// The `Authorization` of a request. `headers` are lowercase and include
/// "host" and "x-amz-date"; `query` is encoded.
fn authorization(
    (access, secret, region): (&str, &str, &str),
    method: &str,
    path: &str,
    query: &[(String, String)],
    headers: &[(String, String)],
    payload: &str,
) -> String {
    let mut headers = headers.to_vec();
    headers.sort();
    let mut query = query.to_vec();
    query.sort();
    let query = query.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
    let signed = headers.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
    let lines: String = headers.iter().map(|(k, v)| format!("{k}:{}\n", v.trim())).collect();
    let request = format!("{method}\n{path}\n{query}\n{lines}\n{signed}\n{payload}");
    let date = headers.iter().find(|(k, _)| k == "x-amz-date").map_or("", |(_, v)| v.as_str());
    let day = date.get(..8).unwrap_or("");
    let scope = format!("{day}/{region}/s3/aws4_request");
    let text = format!("AWS4-HMAC-SHA256\n{date}\n{scope}\n{}", hex(&sha2::Sha256::digest(request.as_bytes())));
    let key = mac(&mac(&mac(&mac(format!("AWS4{secret}").as_bytes(), day), region), "s3"), "aws4_request");
    let signature = hex(&mac(&key, &text));
    format!("AWS4-HMAC-SHA256 Credential={access}/{scope},SignedHeaders={signed},Signature={signature}")
}

// ------------------------------------------------------------------ places

/// The server and what comes before every path of the account.
#[derive(Clone, Debug, PartialEq)]
struct Server {
    /// `https://host[:port]`
    origin: String,
    host: String,
    /// "bucket/folder", empty when the account shows all buckets.
    base: String,
}

fn server(p: &CloudProfile) -> Result<Server, String> {
    let url = with_scheme(&p.endpoint);
    let (scheme, rest) = url.split_once("://").ok_or("S3: не указан сервер")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let default = if scheme == "https" { ":443" } else { ":80" };
    let host = host.strip_suffix(default).unwrap_or(host).to_lowercase();
    if host.is_empty() || host.contains('@') {
        return Err("S3: не указан сервер".into());
    }
    let base = [path, &p.root_path].iter().flat_map(|s| s.split('/')).filter(|s| !s.is_empty()).collect::<Vec<_>>();
    Ok(Server { origin: format!("{scheme}://{host}"), host, base: base.join("/") })
}

/// Bucket and key of `rel`; the bucket is empty at the list of buckets.
fn locate(s: &Server, rel: &str) -> (String, String) {
    let rel = rel.trim_matches('/');
    let full = if s.base.is_empty() || rel.is_empty() { format!("{}{rel}", s.base) } else { format!("{}/{rel}", s.base) };
    match full.split_once('/') {
        Some((b, k)) => (b.to_string(), k.to_string()),
        None => (full, String::new()),
    }
}

/// Region in the name of a known server.
fn region_of(host: &str) -> String {
    let parts: Vec<&str> = host.split('.').collect();
    let found = if host.ends_with("r2.cloudflarestorage.com") {
        Some("auto")
    } else if host == "storage.yandexcloud.net" {
        Some("ru-central1")
    } else {
        // s3.<region>.amazonaws.com, s3.<region>.backblazeb2.com, s3.<region>.wasabisys.com, ...
        (parts.len() >= 4 && parts[0] == "s3").then(|| parts[1]).filter(|r| r.contains('-'))
    };
    found.unwrap_or("us-east-1").to_string()
}

/// Regions the servers named, by origin and bucket.
static REGIONS: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

fn known_region(key: &str) -> Option<String> {
    REGIONS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(key).cloned())
}

fn remember_region(key: String, region: String) {
    REGIONS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(key, region);
}

// ---------------------------------------------------------------- requests

type Response = ureq::http::Response<ureq::Body>;

enum Body<'a> {
    Empty,
    Text(&'a str),
    /// A reader that can be made again for a second try, and its length.
    Stream(&'a dyn Fn() -> Result<Box<dyn std::io::Read + 'a>, String>, u64),
}

fn agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
        crate::ensure_tls_provider();
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_connect(Some(crate::HTTP_CONNECT_TIMEOUT))
            .timeout_send_request(Some(crate::HTTP_SEND_REQUEST_TIMEOUT))
            .timeout_recv_response(Some(crate::HTTP_RESPONSE_TIMEOUT))
            // No overall deadline: large uploads/downloads stream with idle
            // per-read/per-write timeouts instead.
            .timeout_per_read(Some(crate::HTTP_IDLE_TIMEOUT))
            .timeout_per_write(Some(crate::HTTP_IDLE_TIMEOUT))
            .build()
            .new_agent()
    })
}

/// Text of the first element named `tag`.
fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let rest = xml.split_once(&open)?.1;
    let close = format!("</{tag}>");
    let text = rest.split_once(&close)?.0;
    Some(quick_xml::escape::unescape(text).map_or_else(|_| text.to_string(), |t| t.into_owned()))
}

const MAX_XML_BODY: u64 = 16 << 20;

fn body_text(r: &mut Response) -> Result<String, String> {
    let mut out = Vec::new();
    r.body_mut()
        .as_reader()
        .take(MAX_XML_BODY + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("S3: {e}"))?;
    if out.len() as u64 > MAX_XML_BODY {
        return Err("S3: response too large".into());
    }
    String::from_utf8(out).map_err(|e| format!("S3: invalid UTF-8: {e}"))
}

/// Validates a 200 OK XML response that may carry an in-body `<Error>` or be
/// truncated mid-stream (CopyObject, CompleteMultipartUpload).
fn verify_xml_result(xml: &str, expected_root: &str) -> Result<(), String> {
    let mut reader = Reader::from_str(xml);
    let mut stack: Vec<String> = Vec::new();
    let mut root_count = 0usize;
    let mut saw_root = false;
    let mut saw_confirm = false;
    let mut text = String::new();
    loop {
        match reader.read_event().map_err(|e| format!("S3: {e}"))? {
            Event::Start(e) => {
                let name = e.local_name().as_ref().to_string();
                if stack.is_empty() {
                    root_count += 1;
                    if root_count > 1 {
                        return Err("S3: unexpected extra XML root".into());
                    }
                    if name == "Error" {
                        return Err(failure(200, xml));
                    }
                    if name != expected_root {
                        return Err(format!("S3: unexpected XML root <{name}>"));
                    }
                    saw_root = true;
                }
                stack.push(name);
                text.clear();
            }
            Event::Empty(e) => {
                let name = e.local_name().as_ref().to_string();
                if stack.is_empty() {
                    if name == "Error" {
                        return Err(failure(200, xml));
                    }
                    return Err(format!("S3: empty XML root <{name}/>"));
                }
            }
            Event::Text(t) => text.push_str(&t.xml10_content()),
            Event::GeneralRef(r) => text.push_str(&crate::webdav::xml_ref(&r)),
            Event::CData(t) => text.push_str(&t),
            Event::End(e) => {
                let end = e.local_name().as_ref().to_string();
                let Some(open) = stack.pop() else {
                    return Err("S3: mismatched XML end tag".into());
                };
                if open != end {
                    return Err("S3: mismatched XML end tag".into());
                }
                if stack.len() == 1
                    && matches!(open.as_str(), "ETag" | "LastModified" | "Key")
                    && !text.trim().is_empty()
                {
                    saw_confirm = true;
                }
                text.clear();
            }
            Event::Eof => {
                if !stack.is_empty() || !saw_root || !saw_confirm {
                    return Err("S3: incomplete XML response".into());
                }
                return Ok(());
            }
            _ => {}
        }
    }
}

fn failure(status: u16, text: &str) -> String {
    match (xml_text(text, "Code"), xml_text(text, "Message")) {
        (Some(c), Some(m)) => format!("S3 {status} {c}: {m}"),
        (Some(c), None) => format!("S3 {status} {c}"),
        _ => format!("S3: http status: {status}"),
    }
}

/// Sends a signed request. A server that names another region is asked again.
fn call(
    p: &CloudProfile,
    method: &str,
    (bucket, key): (&str, &str),
    query: &[(&str, &str)],
    extra: &[(&str, String)],
    body: Body,
) -> Result<Response, String> {
    let s = server(p)?;
    let place = format!("{}/{bucket}", s.origin);
    let mut region = known_region(&place).unwrap_or_else(|| region_of(&s.host));
    let path = match (bucket, key) {
        ("", _) => "/".to_string(),
        (b, "") => format!("/{}", pct_encode(b)),
        (b, k) => format!("/{}/{}", pct_encode(b), encode_key(k)),
    };
    let query: Vec<(String, String)> = query.iter().map(|(k, v)| (pct_encode(k), pct_encode(v))).collect();
    let payload = match &body {
        Body::Empty => EMPTY_SHA256.to_string(),
        Body::Text(t) => hex(&sha2::Sha256::digest(t.as_bytes())),
        // Hashing would read the file twice; TLS guards the way.
        Body::Stream(..) => UNSIGNED.to_string(),
    };
    for last in [false, true] {
        // Amazon answers for a bucket only at the address of its region.
        let host = if s.host.ends_with(".amazonaws.com") && known_region(&place).is_some() {
            format!("s3.{region}.amazonaws.com")
        } else {
            s.host.clone()
        };
        let origin = s.origin.replace(&s.host, &host);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let mut headers: Vec<(String, String)> = vec![
            ("host".into(), host),
            ("x-amz-date".into(), timestamp(now)),
            ("x-amz-content-sha256".into(), payload.clone()),
        ];
        headers.extend(extra.iter().map(|(k, v)| (k.to_string(), v.clone())));
        let auth = authorization((&p.username, &p.secret, &region), method, &path, &query, &headers, &payload);
        let mut url = format!("{origin}{path}");
        if !query.is_empty() {
            let q: Vec<String> = query.iter().map(|(k, v)| format!("{k}={v}")).collect();
            url = format!("{url}?{}", q.join("&"));
        }
        let mut request = ureq::http::Request::builder().method(method).uri(&url);
        for (k, v) in headers.iter().filter(|(k, _)| k != "host") {
            request = request.header(k, v);
        }
        if !p.username.is_empty() {
            request = request.header("authorization", auth);
        }
        let sent = match &body {
            Body::Empty if matches!(method, "PUT" | "POST") => agent().run(request.body("").map_err(|e| e.to_string())?),
            Body::Empty => agent().run(request.body(()).map_err(|e| e.to_string())?),
            Body::Text(t) => agent().run(request.body(*t).map_err(|e| e.to_string())?),
            Body::Stream(open, len) => {
                let mut reader = open()?;
                let request = request.header("content-length", len.to_string());
                let body = ureq::SendBody::from_reader(&mut reader);
                agent().run(request.body(body).map_err(|e| e.to_string())?)
            }
        };
        let mut resp = sent.map_err(|e| {
            let text = e.to_string();
            if text.contains(CANCELLED) { CANCELLED.to_string() } else { format!("S3: {text}") }
        })?;
        let status = resp.status().as_u16();
        if resp.status().is_success() {
            return Ok(resp);
        }
        let named = resp.headers().get("x-amz-bucket-region").and_then(|v| v.to_str().ok()).map(str::to_string);
        let text = body_text(&mut resp).unwrap_or_default();
        let other = named.or_else(|| xml_text(&text, "Region")).filter(|r| {
            *r != region && !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
        match other {
            Some(r) if !last && matches!(status, 301 | 307 | 400 | 403) => {
                remember_region(place.clone(), r.clone());
                region = r;
            }
            _ => return Err(failure(status, &text)),
        }
    }
    Err("S3: unexpected answer".into())
}

/// Runs a request whose answer is a text. Some answers of success carry an
/// error inside.
fn call_text(
    p: &CloudProfile,
    method: &str,
    at: (&str, &str),
    query: &[(&str, &str)],
    extra: &[(&str, String)],
    body: Body,
) -> Result<String, String> {
    let mut resp = call(p, method, at, query, extra, body)?;
    let text = body_text(&mut resp)?;
    if text.contains("<Error") { Err(failure(resp.status().as_u16(), &text)) } else { Ok(text) }
}

// ---------------------------------------------------------------- listings

#[derive(Debug, Default, PartialEq)]
struct Object {
    key: String,
    size: u64,
    size_parsed: bool,
    modified: Option<i64>,
    etag: Option<String>,
}

#[derive(Debug, Default, PartialEq)]
struct Page {
    objects: Vec<Object>,
    prefixes: Vec<String>,
    /// Where the next page starts.
    next: Option<String>,
}

/// Reads a `ListObjectsV2` or `ListAllMyBuckets` answer (buckets come as
/// prefixes). Names are percent-encoded when `encoded`.
fn parse_page(xml: &str, encoded: bool) -> Result<Page, String> {
    let name = |s: &str| if encoded { decode(s) } else { s.to_string() };
    let mut reader = Reader::from_str(xml);
    let (mut page, mut path, mut text) = (Page::default(), Vec::<String>::new(), String::new());
    let mut object = Object::default();
    loop {
        match reader.read_event().map_err(|e| format!("S3: {e}"))? {
            Event::Start(e) => {
                path.push(e.local_name().as_ref().to_string());
                text.clear();
            }
            Event::Text(t) => text.push_str(&t.xml10_content()),
            Event::GeneralRef(r) => text.push_str(&crate::webdav::xml_ref(&r)),
            Event::CData(t) => text.push_str(&t),
            Event::End(_) => {
                let tag = path.pop().unwrap_or_default();
                let parent = path.last().map_or("", String::as_str);
                match (parent, tag.as_str()) {
                    ("Contents", "Key") => object.key = name(&text),
                    ("Contents", "Size") => {
                        if let Ok(n) = text.trim().parse::<u64>() {
                            object.size = n;
                            object.size_parsed = true;
                        }
                    }
                    ("Contents", "LastModified") => object.modified = parse_rfc3339(&text),
                    ("Contents", "ETag") => {
                        let t = text.trim();
                        if !t.is_empty() {
                            object.etag = Some(t.to_string());
                        }
                    }
                    (_, "Contents") => page.objects.push(std::mem::take(&mut object)),
                    ("CommonPrefixes", "Prefix") => page.prefixes.push(name(&text)),
                    ("Bucket", "Name") => page.prefixes.push(text.clone()),
                    (_, "NextContinuationToken") => page.next = Some(text.clone()),
                    _ => {}
                }
                text.clear();
            }
            Event::Eof => {
                if !path.is_empty() {
                    return Err("S3: truncated XML".into());
                }
                return Ok(page);
            }
            _ => {}
        }
    }
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(if b[i] == b'+' { b' ' } else { b[i] }));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Calls `each` with every page of the keys that start with `prefix`.
fn pages(
    p: &CloudProfile,
    bucket: &str,
    prefix: &str,
    flat: bool,
    mut each: impl FnMut(Page) -> Result<bool, String>,
) -> Result<(), String> {
    let mut token: Option<String> = None;
    // A server that always names another page must not keep us for ever.
    for _ in 0..MAX_PAGES {
        let mut query = vec![("list-type", "2"), ("encoding-type", "url"), ("prefix", prefix)];
        if !flat {
            query.push(("delimiter", "/"));
        }
        if let Some(t) = &token {
            query.push(("continuation-token", t));
        }
        let xml = call_text(p, "GET", (bucket, ""), &query, &[], Body::Empty)?;
        let page = parse_page(&xml, xml.contains("<EncodingType>url</EncodingType>"))?;
        let next = page.next.clone();
        if !each(page)? || next.is_none() || next == token {
            return Ok(());
        }
        token = next;
    }
    Err("S3: слишком длинный список".into())
}

/// Every key under the folder `key`, its own marker included.
fn keys_under(p: &CloudProfile, bucket: &str, key: &str) -> Result<Vec<Object>, String> {
    let mut out = Vec::new();
    pages(p, bucket, &format!("{key}/"), true, |page| {
        out.extend(page.objects);
        Ok(true)
    })?;
    Ok(out)
}

pub fn list(p: &CloudProfile, rel_path: &str) -> Result<Vec<RemoteEntry>, String> {
    let rel = rel_path.trim_matches('/');
    let (bucket, key) = locate(&server(p)?, rel);
    let entry = |name: &str, is_dir: bool, size: u64, modified: Option<i64>| RemoteEntry {
        name: name.to_string(),
        rel_path: if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") },
        is_dir,
        size,
        modified_unix: modified,
        remote_id: None,
        thumbnail_url: None,
        parent_id: None,
        media: None,
    };
    if bucket.is_empty() {
        let xml = call_text(p, "GET", ("", ""), &[], &[], Body::Empty)?;
        return Ok(parse_page(&xml, false)?.prefixes.iter().map(|b| entry(b, true, 0, None)).collect());
    }
    let prefix = if key.is_empty() { String::new() } else { format!("{key}/") };
    let (mut out, mut found) = (Vec::new(), false);
    pages(p, &bucket, &prefix, false, |page| {
        for dir in &page.prefixes {
            found = true;
            let name = dir.strip_prefix(&prefix).unwrap_or(dir).trim_end_matches('/');
            // "a//b": a name the file list cannot show.
            if !bad_name(name) {
                out.push(entry(name, true, 0, None));
            }
        }
        for o in &page.objects {
            found = true;
            let name = o.key.strip_prefix(&prefix).unwrap_or(&o.key);
            if !bad_name(name) {
                out.push(entry(name, false, o.size, o.modified));
            }
        }
        Ok(true)
    })?;
    if !found && !key.is_empty() {
        return Err("S3: 404 not found".into());
    }
    Ok(out)
}

/// Whether something is stored at `key`, as a file or a folder.
fn exists(p: &CloudProfile, bucket: &str, key: &str) -> Result<bool, String> {
    let mut found = false;
    let slash = format!("{key}/");
    pages(p, bucket, key, false, |page| {
        found = page.objects.iter().any(|o| o.key == key) || page.prefixes.contains(&slash);
        // Keys come in order: past "key/" it can only be missing.
        let past = page.objects.last().is_some_and(|o| o.key > slash) || page.prefixes.last().is_some_and(|d| *d > slash);
        Ok(!found && !past)
    })?;
    Ok(found)
}

// --------------------------------------------------------------- transfers

pub fn download(p: &CloudProfile, rel_path: &str, dest: &Path, progress: &dyn Progress) -> Result<(), String> {
    let (bucket, key) = locate(&server(p)?, rel_path);
    if key.is_empty() {
        return Err(UNSUPPORTED.into());
    }
    let mut resp = call(p, "GET", (&bucket, &key), &[], &[], Body::Empty)?;
    let len: Option<u64> = resp.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse().ok());
    let (mut out, guard) = crate::ExclusivePart::create(dest)?;
    let got = copy_with(&mut resp.body_mut().as_reader(), &mut out, progress)?;
    match len {
        Some(l) if l != got => Err(format!("S3: получено {got} из {l} байт")),
        _ => {
            guard.keep();
            Ok(())
        }
    }
}

fn join(dir: &str, name: &str) -> String {
    let dir = dir.trim_matches('/');
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

fn bad_name(name: &str) -> bool {
    name.is_empty() || name == "." || name == ".." || name.contains('/')
}

/// Bucket and key for a new item; none at the list of buckets.
fn target(p: &CloudProfile, dir: &str, name: &str) -> Result<(String, String), String> {
    if bad_name(name) {
        return Err(format!("S3: недопустимое имя: {}", name.escape_debug()));
    }
    let (bucket, key) = locate(&server(p)?, &join(dir, name));
    if key.is_empty() { Err(UNSUPPORTED.into()) } else { Ok((bucket, key)) }
}

pub fn put(
    p: &CloudProfile,
    local_src: &Path,
    remote_dir: &str,
    remote_name: &str,
    overwrite: bool,
    progress: &dyn Progress,
) -> Result<(), String> {
    let (bucket, key) = target(p, remote_dir, remote_name)?;
    if !overwrite && exists(p, &bucket, &key)? {
        return Err(format!("S3: «{remote_name}» уже существует"));
    }
    let size = std::fs::metadata(local_src).map_err(|e| e.to_string())?.len();
    let part = |from: u64, len: u64| -> Result<Box<dyn std::io::Read + '_>, String> {
        use std::io::Seek as _;
        let mut f = std::fs::File::open(local_src).map_err(|e| e.to_string())?;
        f.seek(std::io::SeekFrom::Start(from)).map_err(|e| e.to_string())?;
        Ok(Box::new(ProgressReader::new(f.take(len), progress)))
    };
    if size < MULTIPART_FROM {
        let open = || part(0, size);
        return call_text(p, "PUT", (&bucket, &key), &[], &[], Body::Stream(&open, size)).map(|_| ());
    }
    let xml = call_text(p, "POST", (&bucket, &key), &[("uploads", "")], &[], Body::Empty)?;
    let id = xml_text(&xml, "UploadId").ok_or("S3: no upload id")?;
    let upload = || -> Result<(), String> {
        let step = PART.max(size.div_ceil(MAX_PARTS));
        let mut done = String::from("<CompleteMultipartUpload>");
        for n in 0..size.div_ceil(step) {
            let (from, number) = (n * step, (n + 1).to_string());
            let len = step.min(size - from);
            let open = || part(from, len);
            let query = [("partNumber", number.as_str()), ("uploadId", id.as_str())];
            let resp = call(p, "PUT", (&bucket, &key), &query, &[], Body::Stream(&open, len))?;
            let tag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).ok_or("S3: no ETag")?;
            let tag = quick_xml::escape::escape(tag);
            done += &format!("<Part><PartNumber>{number}</PartNumber><ETag>{tag}</ETag></Part>");
        }
        done += "</CompleteMultipartUpload>";
        let xml = call_text(p, "POST", (&bucket, &key), &[("uploadId", &id)], &[], Body::Text(&done))?;
        verify_xml_result(&xml, "CompleteMultipartUploadResult")
    };
    let result = upload();
    if result.is_err() {
        // Parts left behind would be stored (and paid for) unseen.
        let _ = call(p, "DELETE", (&bucket, &key), &[("uploadId", &id)], &[], Body::Empty);
    }
    result
}

fn put_marker(p: &CloudProfile, bucket: &str, key: &str) -> Result<(), String> {
    call_text(p, "PUT", (bucket, &format!("{key}/")), &[], &[], Body::Empty).map(|_| ())
}

pub fn mkdir(p: &CloudProfile, parent_rel: &str, name: &str) -> Result<(), String> {
    let (bucket, key) = target(p, parent_rel, name)?;
    if exists(p, &bucket, &key)? {
        return Err(format!("S3: «{name}» уже существует"));
    }
    put_marker(p, &bucket, &key)
}

/// Runs `work` for every item on several connections; stops at an error.
fn for_all<T: Sync>(items: &[T], work: impl Fn(&T) -> Result<(), String> + Sync) -> Result<(), String> {
    let (next, problem) = (std::sync::atomic::AtomicUsize::new(0), Mutex::new(None));
    std::thread::scope(|s| {
        for _ in 0..PARALLEL.min(items.len()) {
            s.spawn(|| {
                while problem.lock().is_ok_and(|p| p.is_none()) {
                    let Some(item) = items.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) else { return };
                    if let Err(e) = work(item) {
                        problem.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(e);
                    }
                }
            });
        }
    });
    problem.into_inner().unwrap_or_else(|e| e.into_inner()).map_or(Ok(()), Err)
}

fn remove_key(p: &CloudProfile, bucket: &str, key: &str) -> Result<(), String> {
    call(p, "DELETE", (bucket, key), &[], &[], Body::Empty).map(|_| ())
}

/// A folder that lost its last item would vanish: gives it a marker.
fn keep_parent(p: &CloudProfile, bucket: &str, key: &str) {
    if let Some((parent, _)) = key.rsplit_once('/')
        && let Ok(false) = exists(p, bucket, parent)
    {
        let _ = put_marker(p, bucket, parent);
    }
}

pub fn delete(p: &CloudProfile, rel_path: &str, is_dir: bool) -> Result<(), String> {
    let (bucket, key) = locate(&server(p)?, rel_path);
    if key.is_empty() {
        // A whole bucket is not deleted from a file list.
        return Err(UNSUPPORTED.into());
    }
    if is_dir {
        for_all(&keys_under(p, &bucket, &key)?, |o| remove_key(p, &bucket, &o.key))?;
    } else {
        remove_key(p, &bucket, &key)?;
    }
    keep_parent(p, &bucket, &key);
    Ok(())
}

/// Deletes ONLY a confirmed empty folder marker (`key/` with size 0), never
/// walking or deleting any child objects under the prefix.
pub fn delete_empty_dir(p: &CloudProfile, rel_path: &str) -> Result<(), String> {
    let (bucket, key) = locate(&server(p)?, rel_path);
    if key.is_empty() {
        return Err(UNSUPPORTED.into());
    }
    let marker = format!("{key}/");
    let objs = keys_under(p, &bucket, &key)?;
    let mut has_marker = false;
    for o in &objs {
        if o.key == marker && o.size_parsed && o.size == 0 {
            has_marker = true;
        } else {
            return Err("S3: папка не пуста".into());
        }
    }
    if has_marker {
        remove_key(p, &bucket, &marker)?;
    }
    keep_parent(p, &bucket, &key);
    Ok(())
}

pub fn rename(p: &CloudProfile, rel_path: &str, new_name: &str) -> Result<(), String> {
    move_to(p, rel_path, crate::split_rel(rel_path).0, new_name)
}

/// Copies on the server, then removes the old objects: S3 has no rename.
pub fn move_to(p: &CloudProfile, rel_path: &str, dest_dir: &str, new_name: &str) -> Result<(), String> {
    let (from_bucket, from) = locate(&server(p)?, rel_path);
    let (bucket, to) = target(p, dest_dir, new_name)?;
    if from.is_empty() {
        return Err(UNSUPPORTED.into());
    }
    if bucket == from_bucket && format!("{to}/").starts_with(&format!("{from}/")) {
        return Err("S3: нельзя переместить папку в саму себя".into());
    }
    if exists(p, &bucket, &to)? {
        return Err(format!("S3: «{new_name}» уже существует"));
    }
    // The object itself, or everything in the folder.
    let mut items = Vec::new();
    pages(p, &from_bucket, &from, false, |page| {
        items.extend(page.objects.into_iter().filter(|o| o.key == from));
        Ok(items.is_empty())
    })?;
    if items.is_empty() {
        items = keys_under(p, &from_bucket, &from)?;
    }
    if items.is_empty() {
        return Err("S3: 404 not found".into());
    }
    if items.iter().any(|o| o.size > MAX_COPY) {
        return Err(UNSUPPORTED.into());
    }
    let new_key = |o: &Object| {
        let rest = o.key.strip_prefix(&from).unwrap_or(&o.key);
        format!("{to}{rest}")
    };
    let created: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let copied = for_all(&items, |o| {
        let source = format!("/{}/{}", pct_encode(&from_bucket), encode_key(&o.key));
        let mut extra = vec![("x-amz-copy-source", source)];
        if let Some(etag) = &o.etag {
            extra.push(("x-amz-copy-source-if-match", etag.clone()));
        }
        let dst = new_key(o);
        let xml = call_text(p, "PUT", (&bucket, &dst), &[], &extra, Body::Empty)?;
        verify_xml_result(&xml, "CopyObjectResult")?;
        created.lock().unwrap_or_else(|e| e.into_inner()).push(dst);
        Ok(())
    });
    if let Err(e) = copied {
        // Roll back only keys we actually created (never unstarted keys).
        let made = created.into_inner().unwrap_or_else(|e| e.into_inner());
        let _ = for_all(&made, |k| remove_key(p, &bucket, k));
        return Err(e);
    }
    for_all(&items, |o| remove_key(p, &from_bucket, &o.key))?;
    keep_parent(p, &from_bucket, &from);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CloudKind, NoProgress};

    fn account(endpoint: &str, root: &str) -> CloudProfile {
        CloudProfile {
            id: "s".into(),
            name: "s".into(),
            kind: CloudKind::S3,
            endpoint: endpoint.into(),
            username: "minioadmin".into(),
            secret: "minioadmin".into(),
            root_path: root.into(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        }
    }

    /// The example of the S3 documentation, "GET Object".
    #[test]
    fn keys_with_entities_stay_whole() {
        let xml = "<ListBucketResult><Contents><Key>a &amp; b&#39;s.txt</Key><Size>5</Size></Contents></ListBucketResult>";
        let page = parse_page(xml, false).unwrap();
        assert_eq!((page.objects[0].key.as_str(), page.objects[0].size), ("a & b's.txt", 5));
    }

    #[test]
    fn signs_like_the_documentation() {
        let h = |k: &str, v: &str| (k.to_string(), v.to_string());
        let headers = [
            h("host", "examplebucket.s3.amazonaws.com"),
            h("range", "bytes=0-9"),
            h("x-amz-content-sha256", EMPTY_SHA256),
            h("x-amz-date", "20130524T000000Z"),
        ];
        let keys = ("AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "us-east-1");
        let auth = authorization(keys, "GET", "/test.txt", &[], &headers, EMPTY_SHA256);
        assert!(auth.ends_with("Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"), "{auth}");
        assert_eq!(timestamp(1369353600), "20130524T000000Z");
        assert_eq!(timestamp(951782400), "20000229T000000Z");
    }

    #[test]
    fn finds_bucket_and_key() {
        let s = server(&account("https://S3.example.com:443/photos/", "2026")).unwrap();
        assert_eq!((s.origin.as_str(), s.base.as_str()), ("https://s3.example.com", "photos/2026"));
        assert_eq!(locate(&s, "a/b.jpg"), ("photos".into(), "2026/a/b.jpg".into()));
        let all = server(&account("http://127.0.0.1:9000", "")).unwrap();
        assert_eq!(locate(&all, ""), (String::new(), String::new()));
        assert_eq!(locate(&all, "photos"), ("photos".into(), String::new()));
        assert_eq!(region_of("s3.eu-central-1.amazonaws.com"), "eu-central-1");
        assert_eq!(region_of("abc.r2.cloudflarestorage.com"), "auto");
        assert_eq!(region_of("s3.example.com"), "us-east-1");
    }

    #[test]
    fn reads_listings() {
        let xml = "<?xml version=\"1.0\"?><ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
            <Prefix>a%2F</Prefix><EncodingType>url</EncodingType><NextContinuationToken>t&amp;1</NextContinuationToken>\
            <Contents><Key>a/%D1%84+1.txt</Key><LastModified>1970-01-02T00:00:00.000Z</LastModified><Size>5</Size></Contents>\
            <CommonPrefixes><Prefix>a/b/</Prefix></CommonPrefixes></ListBucketResult>";
        let page = parse_page(xml, true).unwrap();
        assert_eq!(page.objects, [Object { key: "a/ф 1.txt".into(), size: 5, size_parsed: true, modified: Some(86400), etag: None }]);
        assert_eq!((page.prefixes, page.next), (vec!["a/b/".to_string()], Some("t&1".to_string())));
        let xml = "<ListAllMyBucketsResult><Buckets><Bucket><Name>one</Name></Bucket></Buckets></ListAllMyBucketsResult>";
        assert_eq!(parse_page(xml, false).unwrap().prefixes, ["one"]);
        assert!(failure(403, "<Error><Code>X</Code><Message>a &lt; b</Message></Error>").ends_with("403 X: a < b"));
    }

    /// A server in memory with the bucket "test": enough of S3 for this file.
    /// It checks every signature and gives two keys per page.
    fn fake() -> String {
        use std::collections::BTreeMap;
        use std::io::{BufRead as _, BufReader, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let url = format!("http://{host}");
        let store: std::sync::Arc<Mutex<BTreeMap<String, Vec<u8>>>> = Default::default();
        let error = |code: u16, name: &str| (code, format!("<Error><Code>{name}</Code></Error>").into_bytes());
        let answer = move |method: &str, path: &str, query: &[(String, String)], copy: &str, body: Vec<u8>| {
            let q = |k: &str| query.iter().find(|(n, _)| n == k).map(|(_, v)| decode(v));
            let mut s = store.lock().unwrap();
            if path == "/" {
                return (200, b"<L><Buckets><Bucket><Name>test</Name></Bucket></Buckets></L>".to_vec());
            }
            let full = decode(path);
            let key = full.strip_prefix("/test").unwrap().trim_start_matches('/').to_string();
            match method {
                "GET" if key.is_empty() => {
                    let prefix = q("prefix").unwrap();
                    let mut rows: Vec<(String, String)> = Vec::new();
                    for (k, v) in s.iter().filter(|(k, _)| k.starts_with(&prefix) && !k.starts_with('\0')) {
                        let suffix = k.strip_prefix(&prefix).unwrap_or(k);
                        let cut = suffix.find('/').filter(|_| q("delimiter").is_some());
                        let (name, row) = match cut {
                            Some(i) => {
                                let end = prefix.len() + i + 1;
                                let dir = k.get(..end).unwrap_or(k);
                                (dir, format!("<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>", encode_key(dir)))
                            }
                            None => {
                                let (n, l) = (encode_key(k), v.len());
                                (k.as_str(), format!("<Contents><Key>{n}</Key><Size>{l}</Size></Contents>"))
                            }
                        };
                        if rows.last().is_none_or(|(n, _)| n != name) {
                            rows.push((name.to_string(), row));
                        }
                    }
                    rows.retain(|(n, _)| q("continuation-token").is_none_or(|t| *n > t));
                    let more = rows.len() > 2;
                    rows.truncate(2);
                    let next = if more { format!("<NextContinuationToken>{}</NextContinuationToken>", rows[1].0) } else { String::new() };
                    let rows: String = rows.into_iter().map(|(_, r)| r).collect();
                    (200, format!("<L><EncodingType>url</EncodingType>{next}{rows}</L>").into_bytes())
                }
                "GET" => s.get(&key).map_or_else(|| error(404, "NoSuchKey"), |v| (200, v.clone())),
                "POST" if q("uploads").is_some() => (200, b"<I><UploadId>u&amp;1</UploadId></I>".to_vec()),
                "POST" => {
                    assert_eq!(q("uploadId").unwrap(), "u&1");
                    let parts: Vec<String> = s.keys().filter(|k| k.starts_with('\0')).cloned().collect();
                    let whole = parts.iter().flat_map(|k| s.remove(k).unwrap()).collect();
                    s.insert(key, whole);
                    (200, b"<CompleteMultipartUploadResult><ETag>\"e\"</ETag></CompleteMultipartUploadResult>".to_vec())
                }
                "PUT" if q("partNumber").is_some() => {
                    s.insert(format!("\0{:0>5}", q("partNumber").unwrap()), body);
                    (200, Vec::new())
                }
                "PUT" if !copy.is_empty() => {
                    let from = decode(copy).strip_prefix("/test/").unwrap().to_string();
                    let data = s[&from].clone();
                    // An error may come with the status of a success.
                    if data == b"refuse" {
                        return error(200, "InternalError");
                    }
                    if data == b"truncate" {
                        return (200, b"<CopyObjectResult><ETag>\"e\"".to_vec());
                    }
                    s.insert(key, data);
                    (200, b"<CopyObjectResult><ETag>\"e\"</ETag><LastModified>2026-01-01T00:00:00.000Z</LastModified></CopyObjectResult>".to_vec())
                }
                "PUT" => {
                    s.insert(key, body);
                    (200, Vec::new())
                }
                "DELETE" if q("uploadId").is_some() => {
                    s.retain(|k, _| !k.starts_with('\0'));
                    (204, Vec::new())
                }
                "DELETE" => {
                    s.remove(&key);
                    (204, Vec::new())
                }
                _ => error(405, "MethodNotAllowed"),
            }
        };
        let answer = std::sync::Arc::new(answer);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, answer, host) = (stream.unwrap(), answer.clone(), host.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut lines = Vec::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        if line.trim().is_empty() {
                            break;
                        }
                        lines.push(line.trim().to_string());
                    }
                    let mut first = lines[0].split(' ');
                    let (method, target) = (first.next().unwrap(), first.next().unwrap());
                    let headers: Vec<(String, String)> =
                        lines[1..].iter().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.to_lowercase(), v.trim().to_string())).collect();
                    let get = |k: &str| headers.iter().find(|(n, _)| n == k).map_or(String::new(), |(_, v)| v.clone());
                    let mut body = vec![0; get("content-length").parse().unwrap_or(0)];
                    if reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    let (path, query) = target.split_once('?').unwrap_or((target, ""));
                    let query: Vec<(String, String)> =
                        query.split('&').filter(|q| !q.is_empty()).map(|q| q.split_once('=').unwrap()).map(|(k, v)| (k.into(), v.into())).collect();
                    let signed: Vec<(String, String)> =
                        headers.iter().filter(|(k, _)| k == "host" || k.starts_with("x-amz-")).cloned().collect();
                    let payload = get("x-amz-content-sha256");
                    let region = get("authorization").split('/').nth(2).unwrap_or("").to_string();
                    let right = authorization(("minioadmin", "minioadmin", "far-1"), method, path, &query, &signed, &payload);
                    let sum = hex(&sha2::Sha256::digest(&body));
                    let (code, data) = if get("host") != host || (payload != UNSIGNED && payload != sum) {
                        (400, b"<Error><Code>BadRequest</Code></Error>".to_vec())
                    } else if region != "far-1" {
                        (400, b"<Error><Code>AuthorizationHeaderMalformed</Code><Region>far-1</Region></Error>".to_vec())
                    } else if get("authorization") != right {
                        (403, b"<Error><Code>SignatureDoesNotMatch</Code></Error>".to_vec())
                    } else {
                        answer(method, path, &query, &get("x-amz-copy-source"), body)
                    };
                    let head = format!("HTTP/1.1 {code} X\r\nETag: \"t\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len());
                    let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(&data));
                });
            }
        });
        url
    }

    #[test]
    fn works_with_a_server() {
        let url = fake();
        let (top, p) = (account(&url, ""), account(&url, "test"));
        let names = |p: &CloudProfile, dir: &str| {
            let mut v: Vec<String> = list(p, dir).unwrap().into_iter().map(|e| e.name).collect();
            v.sort();
            v
        };
        assert_eq!(names(&top, ""), ["test"]);
        assert_eq!(mkdir(&top, "", "new").unwrap_err(), UNSUPPORTED);
        assert_eq!(delete(&top, "test", true).unwrap_err(), UNSUPPORTED);
        let dir = std::env::temp_dir().join(format!("folderfox-s3-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (small, big) = (dir.join("a"), dir.join("b"));
        std::fs::write(&small, b"hello").unwrap();
        let data: Vec<u8> = (0..3_500_000u32).map(|i| (i.wrapping_mul(2654435761) >> 11) as u8).collect();
        std::fs::write(&big, &data).unwrap();

        mkdir(&p, "", "Папка 1+2").unwrap();
        assert!(list(&p, "Папка 1+2").unwrap().is_empty());
        assert!(mkdir(&p, "", "Папка 1+2").is_err());
        put(&p, &small, "Папка 1+2", "ф &?#.txt", false, &NoProgress).unwrap();
        assert!(put(&p, &small, "Папка 1+2", "ф &?#.txt", false, &NoProgress).is_err());
        put(&p, &small, "Папка 1+2", "ф &?#.txt", true, &NoProgress).unwrap();
        for n in ["1", "2", "3"] {
            put(&p, &small, "Папка 1+2", n, false, &NoProgress).unwrap();
        }
        put(&p, &big, "Папка 1+2/sub", "big.bin", false, &NoProgress).unwrap();
        assert_eq!(names(&p, "Папка 1+2"), ["1", "2", "3", "sub", "ф &?#.txt"]);
        move_to(&p, "Папка 1+2", "", "moved").unwrap();
        assert!(crate::looks_missing(&list(&p, "Папка 1+2").unwrap_err()));
        assert!(move_to(&p, "moved", "moved/sub", "x").is_err());
        let back = dir.join("back");
        download(&p, "moved/sub/big.bin", &back, &NoProgress).unwrap();
        assert!(std::fs::read(&back).unwrap() == data);
        rename(&p, "moved/ф &?#.txt", "b.txt").unwrap();
        assert_eq!(names(&p, "moved"), ["1", "2", "3", "b.txt", "sub"]);
        // Nothing is lost and nothing is left behind by a failed move.
        std::fs::write(&small, b"refuse").unwrap();
        put(&p, &small, "moved", "bad", false, &NoProgress).unwrap();
        assert!(move_to(&p, "moved", "", "again").is_err());
        assert_eq!((names(&p, "").len(), names(&p, "moved").len()), (1, 6));
        // The folder stays when its last file goes.
        delete(&p, "moved/sub/big.bin", false).unwrap();
        assert!(list(&p, "moved/sub").unwrap().is_empty());
        delete(&p, "moved", true).unwrap();
        assert!(list(&p, "moved").is_err() && list(&p, "").unwrap().is_empty());

        struct Stop;
        impl Progress for Stop {
            fn cancelled(&self) -> bool {
                true
            }
        }
        assert_eq!(put(&p, &big, "", "c.bin", false, &Stop).unwrap_err(), CANCELLED);
        assert!(list(&p, "").unwrap().is_empty());
        let wrong = CloudProfile { secret: "wrong".into(), ..p.clone() };
        assert!(list(&wrong, "").unwrap_err().contains("403"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copy_object_rejects_truncated_xml_and_keeps_source() {
        let url = fake();
        let p = account(&url, "test");
        let dir = std::env::temp_dir().join(format!("folderfox-s3-trunc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("t");
        std::fs::write(&f, b"truncate").unwrap();
        put(&p, &f, "", "orig.txt", false, &NoProgress).unwrap();
        assert!(move_to(&p, "orig.txt", "", "dest.txt").is_err());
        // Source must still exist because CopyObject XML was incomplete.
        let names: Vec<String> = list(&p, "").unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"orig.txt".to_string()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn delete_empty_dir_never_deletes_non_empty_prefix() {
        let url = fake();
        let p = account(&url, "test");
        let dir = std::env::temp_dir().join(format!("folderfox-s3-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x");
        std::fs::write(&f, b"data").unwrap();
        mkdir(&p, "", "box").unwrap();
        put(&p, &f, "box", "keep.txt", false, &NoProgress).unwrap();
        // Must refuse while an object lives under the prefix.
        assert!(delete_empty_dir(&p, "box").is_err());
        assert_eq!(list(&p, "box").unwrap().len(), 1);
        // Once the file is gone, only the empty marker is removed.
        delete(&p, "box/keep.txt", false).unwrap();
        delete_empty_dir(&p, "box").unwrap();
        assert!(list(&p, "box").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn download_refuses_existing_file_without_deleting_it() {
        let url = fake();
        let p = account(&url, "test");
        let dir = std::env::temp_dir().join(format!("folderfox-s3-excl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src");
        let existing = dir.join("taken");
        std::fs::write(&src, b"remote").unwrap();
        std::fs::write(&existing, b"keep-me").unwrap();
        put(&p, &src, "", "r.txt", false, &NoProgress).unwrap();
        assert!(download(&p, "r.txt", &existing, &NoProgress).is_err());
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep-me");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn path_encoding_and_server_normalization_edges() {
        assert_eq!(encode_key("a b/ф+1/%?#.txt"), "a%20b/%D1%84%2B1/%25%3F%23.txt");
        assert_eq!(encode_key(""), "");
        assert_eq!(encode_key("///"), "///");
        assert_eq!(decode(""), "");
        assert_eq!(decode("a%20b+1.txt"), "a b 1.txt");
        assert_eq!(decode("%"), "%");
        assert_eq!(decode("%2"), "%2");
        assert_eq!(decode("%zz"), "%zz");
        assert_eq!(decode("%FF"), "�");
        assert_eq!(decode("%2f"), "/");

        let s = server(&account("https://S3.Example.com:443/photos//2026/", "/a//b/")).unwrap();
        assert_eq!((s.origin.as_str(), s.host.as_str(), s.base.as_str()), ("https://s3.example.com", "s3.example.com", "photos/2026/a/b"));
        let s = server(&account("http://MinIO.Local:80", "")).unwrap();
        assert_eq!((s.origin.as_str(), s.base.as_str()), ("http://minio.local", ""));
        assert!(server(&account("https://user@host", "")).is_err());
        assert!(server(&account("", "")).is_err());
        assert_eq!(locate(&s, ""), (String::new(), String::new()));
        assert_eq!(locate(&s, "///"), (String::new(), String::new()));
        let s = server(&account("https://s3.example.com/", "")).unwrap();
        assert_eq!(locate(&s, "/a/b/"), ("a".into(), "b".into()));
        assert_eq!(region_of("s3.us-gov-west-1.amazonaws.com"), "us-gov-west-1");
        assert_eq!(region_of("storage.yandexcloud.net"), "ru-central1");
        assert_eq!(region_of("minio.internal"), "us-east-1");
        assert_eq!(join("/a/", "b"), "a/b");
        assert_eq!(join("", "b"), "b");
    }

    #[test]
    fn listing_parser_and_name_edges() {
        let xml = "<L><EncodingType>url</EncodingType><Contents>\
            <Key>a%2Fb%20c+%D1%84</Key><Size>not-a-number</Size>\
            <LastModified>bad</LastModified><ETag></ETag></Contents>\
            <CommonPrefixes><Prefix>a%2F</Prefix></CommonPrefixes></L>";
        let page = parse_page(xml, true).unwrap();
        assert_eq!(page.objects, [Object { key: "a/b c ф".into(), size: 0, size_parsed: false, modified: None, etag: None }]);
        assert_eq!(page.prefixes, ["a/"]);
        let empty = parse_page("<L></L>", false).unwrap();
        assert_eq!(empty, Page::default());
        assert!(parse_page("<L><Contents><Key>broken", false).is_err());

        for bad in ["", ".", "..", "a/b"] {
            assert!(bad_name(bad), "{bad:?}");
        }
        assert!(!bad_name("a b?#.txt") && !bad_name("файл.txt") && !bad_name("a\\b"));
        let p = account("https://s3.example.com/test", "");
        assert!(target(&p, "", "").is_err());
        assert!(target(&p, "", "..").is_err());
        assert!(target(&p, "", "a/b").is_err());
        assert_eq!(target(&p, "dir", "a b.txt").unwrap(), ("test".into(), "dir/a b.txt".into()));
        let root = account("https://s3.example.com", "");
        assert_eq!(target(&root, "", "x").unwrap_err(), UNSUPPORTED);
        assert!(target(&root, "", "").is_err());
    }
}
