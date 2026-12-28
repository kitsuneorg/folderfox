//! **Cloudreve** integration.
//!
//! Cloudreve v4 REST API (`<endpoint>/api/v4`, docs: https://docs.cloudreve.org/en/api/):
//! - every response is HTTP 200 with the envelope `{ "code": 0, "msg": "", "data": ... }`;
//!   a non-zero `code` is an error (`401` = token expired);
//! - auth: `POST /session/token {email,password}` -> `data.token.{access_token,refresh_token}`,
//!   then `Authorization: Bearer <access_token>`; refresh via `POST /session/token/refresh`;
//! - list: `GET /file?uri=cloudreve://my/<path>&page=&page_size=` -> `data.files[]`;
//! - download: `POST /file/url {uris:[..],download:true}` -> `data.urls[].url`;
//! - upload: `PUT /file/upload` creates a session, chunks go to
//!   `POST /file/upload/{session}/{index}` (local / relay policies) or to the remote node URL;
//! - delete: `DELETE /file {uris:[..]}`.
//!
//! Credentials: `username` (account e-mail) + `secret` (password) log in with the API;
//! empty `username` + `secret` uses `secret` as a ready access token. An endpoint
//! containing `/dav`, or a pre-v4 server (no `/api/v4/site/ping`), falls back to WebDAV
//! (`<endpoint>/dav`, needs a WebDAV account/app password).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{CANCELLED, CloudProfile, Progress, ProgressReader, RemoteEntry, copy_with, parse_rfc3339, pct_encode, webdav, with_scheme};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Tokens {
    access: String,
    refresh: String,
}

static TOKENS: OnceLock<Mutex<HashMap<(String, String), (String, Tokens)>>> = OnceLock::new();
static V4_CACHE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();

fn tokens() -> &'static Mutex<HashMap<(String, String), (String, Tokens)>> {
    TOKENS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drops any cached bearer/refresh tokens for `p` (called when an account is edited or removed).
pub(crate) fn evict(p: &CloudProfile) {
    let key = (site_base(p), p.username.trim().to_string());
    tokens().lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
}

fn v4_cache() -> &'static Mutex<HashMap<String, bool>> {
    V4_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Short-timeout agent for API calls; transfers use `transfer_agent`.
fn api_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        crate::ensure_tls_provider();
        ureq::Agent::config_builder()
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

/// Agent for file transfers: no overall deadline (large files), only
/// per-phase and idle read/write timeouts.
fn transfer_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        crate::ensure_tls_provider();
        ureq::Agent::config_builder()
            .timeout_connect(Some(crate::HTTP_CONNECT_TIMEOUT))
            .timeout_send_request(Some(crate::HTTP_SEND_REQUEST_TIMEOUT))
            .timeout_recv_response(Some(crate::HTTP_RESPONSE_TIMEOUT))
            .timeout_per_read(Some(crate::HTTP_IDLE_TIMEOUT))
            .timeout_per_write(Some(crate::HTTP_IDLE_TIMEOUT))
            .build()
            .into()
    })
}

fn uses_webdav_endpoint(p: &CloudProfile) -> bool {
    p.endpoint.contains("/dav")
}

fn dav_profile(p: &CloudProfile) -> CloudProfile {
    let mut copy = p.clone();
    if !copy.endpoint.contains("/dav") {
        copy.endpoint = format!("{}/dav", with_scheme(&copy.endpoint));
    }
    copy
}

/// Site root without `/api/v4` suffix.
pub fn site_base(p: &CloudProfile) -> String {
    let b = with_scheme(&p.endpoint);
    let b = b.trim_end_matches('/');
    let b = b.strip_suffix("/api/v4").unwrap_or(b);
    b.to_string()
}

fn api_url(p: &CloudProfile, path: &str) -> String {
    format!("{}/api/v4{path}", site_base(p))
}

/// `cloudreve://my/<rel>` with every segment percent-encoded.
pub fn file_uri(rel_path: &str) -> String {
    let rel = rel_path.trim_matches('/');
    if rel.is_empty() {
        "cloudreve://my".to_string()
    } else {
        let enc: Vec<String> = rel.split('/').filter(|s| !s.is_empty()).map(pct_encode).collect();
        format!("cloudreve://my/{}", enc.join("/"))
    }
}

// ---------------------------------------------------------------- parsing

/// Unwraps the Cloudreve envelope into `data` or an error message.
pub(crate) fn parse_envelope(v: Value) -> Result<Value, (i64, String)> {
    let code = v.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code == 0 {
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    } else {
        let msg = v.get("msg").and_then(Value::as_str).unwrap_or("").to_string();
        let err = v.get("error").and_then(Value::as_str).unwrap_or("");
        let text = match (msg.is_empty(), err.is_empty()) {
            (false, false) => format!("{msg}: {err}"),
            (false, true) => msg,
            (true, false) => err.to_string(),
            _ => format!("код {code}"),
        };
        Err((code, text))
    }
}

fn parse_tokens(data: &Value) -> Result<Tokens, String> {
    let t = data.get("token").unwrap_or(data);
    let access = t.get("access_token").and_then(Value::as_str).unwrap_or("");
    let refresh = t.get("refresh_token").and_then(Value::as_str).unwrap_or("");
    if access.is_empty() {
        return Err("Cloudreve не вернул access_token".into());
    }
    Ok(Tokens { access: access.into(), refresh: refresh.into() })
}

#[derive(Deserialize, Default)]
struct ListData {
    #[serde(default)]
    files: Vec<CrFile>,
    #[serde(default)]
    pagination: Pagination,
    #[serde(default)]
    storage_policy: Option<ListPolicy>,
}

#[derive(Deserialize, Default)]
struct Pagination {
    #[serde(default)]
    next_token: Option<String>,
    #[serde(default)]
    is_cursor: bool,
}

#[derive(Deserialize)]
struct ListPolicy {
    #[serde(default)]
    id: String,
}

#[derive(Deserialize)]
struct CrFile {
    /// 0 = file, 1 = folder.
    #[serde(rename = "type", default)]
    kind: i64,
    #[serde(default)]
    id: String,
    name: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    updated_at: Option<String>,
}

fn parse_list(data: Value, parent_rel: &str) -> Result<(Vec<RemoteEntry>, Pagination, String), String> {
    let d: ListData = serde_json::from_value(data).map_err(|e| format!("Cloudreve list JSON: {e}"))?;
    let rel = parent_rel.trim_matches('/');
    let entries = d
        .files
        .into_iter()
        .map(|f| {
            let is_dir = f.kind == 1;
            RemoteEntry {
                rel_path: if rel.is_empty() { f.name.clone() } else { format!("{rel}/{}", f.name) },
                name: f.name,
                is_dir,
                size: if is_dir { 0 } else { f.size },
                modified_unix: f.updated_at.as_deref().and_then(parse_rfc3339),
                remote_id: if f.id.is_empty() { None } else { Some(f.id) },
                thumbnail_url: None,
                parent_id: None,
                media: None,
            }
        })
        .collect();
    let policy = d.storage_policy.map(|p| p.id).unwrap_or_default();
    Ok((entries, d.pagination, policy))
}

/// First download URL from a `/file/url` response, made absolute.
fn parse_download_url(data: &Value, site: &str) -> Result<String, String> {
    let url = data
        .get("urls")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|u| u.get("url"))
        .and_then(Value::as_str)
        .ok_or("Cloudreve не вернул ссылку скачивания")?;
    Ok(if url.starts_with('/') { format!("{site}{url}") } else { url.to_string() })
}

#[derive(Debug, PartialEq, Eq)]
struct UploadSession {
    id: String,
    chunk_size: u64,
    remote_urls: Vec<String>,
    credential: String,
    /// `local`, `remote`, `s3`, ...
    policy_type: String,
    relay: bool,
}

fn parse_upload_session(data: &Value) -> Result<UploadSession, String> {
    let id = data.get("session_id").and_then(Value::as_str).ok_or("Cloudreve не создал сессию загрузки")?;
    let sp = data.get("storage_policy");
    Ok(UploadSession {
        id: id.to_string(),
        chunk_size: data.get("chunk_size").and_then(Value::as_u64).unwrap_or(0),
        remote_urls: data
            .get("upload_urls")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|u| u.as_str().map(String::from)).collect())
            .unwrap_or_default(),
        credential: data.get("credential").and_then(Value::as_str).unwrap_or("").to_string(),
        policy_type: sp.and_then(|s| s.get("policy_type")).and_then(Value::as_str).unwrap_or("local").to_string(),
        relay: sp.and_then(|s| s.get("relay")).and_then(Value::as_bool).unwrap_or(false),
    })
}

// ---------------------------------------------------------------- transport

enum Method {
    Get,
    Post,
    Put,
    Delete,
}

fn raw_call(
    agent: &ureq::Agent,
    p: &CloudProfile,
    method: &Method,
    path: &str,
    query: &[(&str, String)],
    body: Option<&Value>,
    bearer: Option<&str>,
) -> Result<Value, String> {
    let url = api_url(p, path);
    let empty = json!({});
    let body = body.unwrap_or(&empty);
    let auth = bearer.map(|t| format!("Bearer {t}"));
    let result = match method {
        Method::Get => {
            let mut req = agent.get(&url).header("Accept", "application/json");
            if let Some(a) = &auth {
                req = req.header("Authorization", a);
            }
            for (k, v) in query {
                req = req.query(*k, v);
            }
            req.call()
        }
        Method::Post => {
            let mut req = agent.post(&url);
            if let Some(a) = &auth {
                req = req.header("Authorization", a);
            }
            req.send_json(body)
        }
        Method::Put => {
            let mut req = agent.put(&url);
            if let Some(a) = &auth {
                req = req.header("Authorization", a);
            }
            req.send_json(body)
        }
        Method::Delete => {
            let mut req = agent.delete(&url).force_send_body();
            if let Some(a) = &auth {
                req = req.header("Authorization", a);
            }
            req.send_json(body)
        }
    };
    let mut resp = result.map_err(|e| format!("Cloudreve {path}: {e}"))?;
    resp.body_mut()
        .read_json()
        .map_err(|e| format!("Cloudreve {path}: ответ не JSON ({e}); это точно Cloudreve v4?"))
}

fn login(agent: &ureq::Agent, p: &CloudProfile) -> Result<Tokens, String> {
    let body = json!({ "email": p.username.trim(), "password": p.secret });
    let v = raw_call(agent, p, &Method::Post, "/session/token", &[], Some(&body), None)?;
    let data = parse_envelope(v).map_err(|(_, m)| format!("Cloudreve вход: {m}"))?;
    parse_tokens(&data)
}

fn refresh(agent: &ureq::Agent, p: &CloudProfile, old: &Tokens) -> Result<Tokens, String> {
    let body = json!({ "refresh_token": old.refresh });
    let v = raw_call(agent, p, &Method::Post, "/session/token/refresh", &[], Some(&body), None)?;
    let data = parse_envelope(v).map_err(|(_, m)| m)?;
    parse_tokens(&data)
}

/// Current bearer token: static token, cached login, or a fresh login.
fn bearer(agent: &ureq::Agent, p: &CloudProfile, force_new: bool) -> Result<String, String> {
    let user = p.username.trim();
    let secret = p.secret.trim();
    if secret.is_empty() {
        return Err("Укажите пароль (или токен доступа) для Cloudreve".into());
    }
    if user.is_empty() {
        return Ok(secret.strip_prefix("Bearer ").unwrap_or(secret).trim().to_string());
    }
    let key = (site_base(p), user.to_string());
    let cached = tokens()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .filter(|(cached_secret, _)| cached_secret == secret)
        .map(|(_, t)| t.clone());
    if !force_new
        && let Some(t) = &cached
    {
        return Ok(t.access.clone());
    }
    let fresh = match cached {
        Some(old) if !old.refresh.is_empty() => refresh(agent, p, &old).or_else(|_| login(agent, p))?,
        _ => login(agent, p)?,
    };
    tokens().lock().unwrap_or_else(|e| e.into_inner()).insert(key, (secret.to_string(), fresh.clone()));
    Ok(fresh.access)
}

/// Authenticated API call returning `data`; retries once with a new token on `401`.
fn api(
    p: &CloudProfile,
    method: Method,
    path: &str,
    query: &[(&str, String)],
    body: Option<&Value>,
) -> Result<Value, String> {
    let agent = api_agent();
    let can_relogin = !p.username.trim().is_empty();
    let mut token = bearer(&agent, p, false)?;
    for attempt in 0..2 {
        let v = match raw_call(&agent, p, &method, path, query, body, Some(&token)) {
            Err(e) if attempt == 0 && can_relogin && e.contains("401") => {
                token = bearer(&agent, p, true)?;
                continue;
            }
            other => other?,
        };
        match parse_envelope(v) {
            Ok(d) => return Ok(d),
            Err((401, _)) if attempt == 0 && can_relogin => {
                token = bearer(&agent, p, true)?;
            }
            Err((_, m)) => return Err(format!("Cloudreve: {m}")),
        }
    }
    Err("Cloudreve: не удалось авторизоваться".into())
}

/// Whether the server speaks API v4 (`/api/v4/site/ping`). Cached per site.
fn is_v4(p: &CloudProfile) -> Result<bool, String> {
    let site = site_base(p);
    if let Some(v) = v4_cache().lock().unwrap_or_else(|e| e.into_inner()).get(&site) {
        return Ok(*v);
    }
    let agent = api_agent();
    let ok = match agent.get(&api_url(p, "/site/ping")).call() {
        Ok(mut r) => r
            .body_mut()
            .read_json::<Value>()
            .map(|v| v.get("code").is_some())
            .unwrap_or(false),
        Err(ureq::Error::StatusCode(404 | 405)) => false,
        Err(e) => return Err(format!("Cloudreve {site}: {e}")),
    };
    v4_cache().lock().unwrap_or_else(|e| e.into_inner()).insert(site, ok);
    Ok(ok)
}

fn use_dav(p: &CloudProfile) -> Result<bool, String> {
    if uses_webdav_endpoint(p) {
        return Ok(true);
    }
    Ok(!is_v4(p)?)
}

// ---------------------------------------------------------------- operations

pub fn list(p: &CloudProfile, rel_path: &str) -> Result<Vec<RemoteEntry>, String> {
    if use_dav(p)? {
        return webdav::list(&dav_profile(p), rel_path);
    }
    let (entries, _) = list_with_policy(p, rel_path)?;
    Ok(entries)
}

type PolicyKey = (String, String, String);
type PolicyEntry = (PolicyKey, std::time::Instant, String);
static POLICIES: Mutex<Vec<PolicyEntry>> = Mutex::new(Vec::new());
const POLICY_TTL: Duration = Duration::from_secs(300);

/// Storage policy id of a folder, remembered for a few minutes so that a job
/// with many files lists the folder once, not once per file.
fn folder_policy(p: &CloudProfile, dir: &str) -> Result<String, String> {
    let key = (site_base(p), p.username.clone(), dir.trim_matches('/').to_string());
    {
        let mut g = POLICIES.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|(_, at, _)| at.elapsed() < POLICY_TTL);
        if let Some((_, _, id)) = g.iter().find(|(k, _, _)| *k == key) {
            return Ok(id.clone());
        }
    }
    let (_, id) = list_with_policy(p, dir)?;
    if !id.is_empty() {
        let mut g = POLICIES.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= 64 {
            g.remove(0);
        }
        g.push((key, std::time::Instant::now(), id.clone()));
    }
    Ok(id)
}

/// Lists a folder (all pages) and returns the folder's storage policy id.
fn list_with_policy(p: &CloudProfile, rel_path: &str) -> Result<(Vec<RemoteEntry>, String), String> {
    const PAGE_SIZE: usize = 500;
    let uri = file_uri(rel_path);
    let mut all = Vec::new();
    let mut policy = String::new();
    let mut page = 0usize;
    let mut next_token = String::new();
    for _ in 0..400 {
        let mut q = vec![("uri", uri.clone()), ("page_size", PAGE_SIZE.to_string())];
        if next_token.is_empty() {
            q.push(("page", page.to_string()));
        } else {
            q.push(("next_page_token", next_token.clone()));
        }
        let data = api(p, Method::Get, "/file", &q, None)?;
        let (entries, pg, pol) = parse_list(data, rel_path)?;
        if policy.is_empty() {
            policy = pol;
        }
        let n = entries.len();
        all.extend(entries);
        match pg.next_token.filter(|t| !t.is_empty()) {
            Some(t) if pg.is_cursor => next_token = t,
            _ if !pg.is_cursor && n >= PAGE_SIZE => page += 1,
            _ => break,
        }
    }
    Ok((all, policy))
}

pub fn download(p: &CloudProfile, entry: &RemoteEntry, dest: &Path, progress: &dyn Progress) -> Result<(), String> {
    if use_dav(p)? {
        return webdav::download(&dav_profile(p), &entry.rel_path, dest, progress);
    }
    let body = json!({ "uris": [file_uri(&entry.rel_path)], "download": true });
    let data = api(p, Method::Post, "/file/url", &[], Some(&body))?;
    let url = parse_download_url(&data, &site_base(p))?;
    // The URL is pre-signed; no Authorization header is sent to it.
    let mut resp = transfer_agent()
        .get(&url)
        .call()
        .map_err(|e| format!("Cloudreve скачивание: {e}"))?;
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let (mut out, guard) = crate::ExclusivePart::create(dest)?;
    copy_with(&mut resp.body_mut().as_reader(), &mut out, progress)?;
    guard.keep();
    Ok(())
}

/// Uploads `src` as `name` into `remote_dir`. A v4 server refuses to upload
/// over an existing file, so with `overwrite` the new file is uploaded under
/// a temporary name and only then swapped in (the old file is never deleted
/// before the upload has succeeded).
pub fn put(
    p: &CloudProfile,
    src: &Path,
    remote_dir: &str,
    name: &str,
    overwrite: bool,
    progress: &dyn Progress,
) -> Result<(), String> {
    if use_dav(p)? {
        return webdav::put(&dav_profile(p), src, remote_dir, name, overwrite, progress);
    }
    let meta = std::fs::metadata(src).map_err(|e| e.to_string())?;
    let size = meta.len();
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let dir = remote_dir.trim_matches('/');
    let target_rel = if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") };
    let policy_id = folder_policy(p, dir)?;
    if policy_id.is_empty() {
        return Err("Cloudreve: не удалось определить политику хранения папки".into());
    }
    // Replacing: upload next to the target under a temporary name first, so
    // the old file is only touched once the new one is complete.
    let upload_rel = if overwrite {
        let tmp = format!(".folderfox-{}-{}.part", std::process::id(), crate::next_seq());
        if dir.is_empty() { tmp } else { format!("{dir}/{tmp}") }
    } else {
        target_rel.clone()
    };
    let body = json!({
        "uri": file_uri(&upload_rel),
        "size": size,
        "policy_id": policy_id,
        "last_modified": mtime_ms,
    });
    let data = api(p, Method::Put, "/file/upload", &[], Some(&body))?;
    let sess = parse_upload_session(&data)?;
    let result = upload_chunks(p, &sess, src, size, progress);
    if result.is_err() {
        let del = json!({ "id": sess.id, "uri": file_uri(&upload_rel) });
        let _ = api(p, Method::Delete, "/file/upload", &[], Some(&del));
        return result;
    }
    if overwrite {
        let tmp_name = folderfox_name_of(&upload_rel);
        let rename_file = |from_rel: &str, new_name: &str| {
            let ren = json!({ "uri": file_uri(from_rel), "new_name": new_name });
            api(p, Method::Post, "/file/rename", &[], Some(&ren)).map(|_| ())
        };
        let swap = (|| {
            // Move the old file aside first, so a failed rename can put it back
            // and the old data is never deleted before the new file is in place.
            let backup_name = format!(".folderfox-{}-{}.bak", std::process::id(), crate::next_seq());
            let backup_rel = if dir.is_empty() { backup_name.clone() } else { format!("{dir}/{backup_name}") };
            let has_old = list(p, dir)?.iter().any(|e| e.name == name);
            if has_old {
                rename_file(&target_rel, &backup_name)?;
            }
            if let Err(e) = rename_file(&upload_rel, name) {
                if has_old {
                    let _ = rename_file(&backup_rel, name);
                }
                return Err(e);
            }
            if has_old {
                let del = json!({ "uris": [file_uri(&backup_rel)] });
                let _ = api(p, Method::Delete, "/file", &[], Some(&del));
            }
            Ok(())
        })();
        if let Err(e) = swap {
            return Err(format!("Cloudreve: файл загружен как {tmp_name}, заменить не удалось: {e}"));
        }
    }
    Ok(())
}

fn folderfox_name_of(rel: &str) -> String {
    crate::split_rel(rel).1.to_string()
}

fn upload_chunks(p: &CloudProfile, sess: &UploadSession, src: &Path, size: u64, progress: &dyn Progress) -> Result<(), String> {
    use std::io::Read as _;
    let via_api = sess.policy_type == "local" || sess.relay;
    if !via_api && sess.policy_type != "remote" {
        return Err(format!(
            "Cloudreve: политика хранения «{}» не поддерживается для загрузки; используйте WebDAV (…/dav)",
            sess.policy_type
        ));
    }
    let agent = transfer_agent();
    let chunk = if sess.chunk_size == 0 { size.max(1) } else { sess.chunk_size };
    let mut file = std::fs::File::open(src).map_err(|e| e.to_string())?;
    let total = if size == 0 { 1 } else { size.div_ceil(chunk) };
    let token = if via_api { Some(bearer(&api_agent(), p, false)?) } else { None };
    for idx in 0..total {
        let want = chunk.min(size - idx * chunk);
        let req = if via_api {
            agent
                .post(&api_url(p, &format!("/file/upload/{}/{idx}", sess.id)))
                .header("Authorization", &format!("Bearer {}", token.as_deref().unwrap_or("")))
        } else {
            let base = sess.remote_urls.first().ok_or("Cloudreve: нет URL удалённого узла")?;
            agent
                .post(base)
                .query("chunk", idx.to_string())
                .header("Authorization", &format!("Bearer {}", sess.credential))
        };
        // The part streams from the file; the explicit length keeps it from
        // being sent chunked.
        let mut part = ProgressReader::new((&mut file).take(want), progress);
        let sent = req
            .header("Content-Type", "application/octet-stream")
            .header("Content-Length", want.to_string())
            .send(ureq::SendBody::from_reader(&mut part));
        let mut resp = match sent {
            Ok(r) => r,
            Err(_) if progress.cancelled() => return Err(CANCELLED.into()),
            Err(e) => return Err(format!("Cloudreve загрузка части {idx}: {e}")),
        };
        if let Ok(v) = resp.body_mut().read_json::<Value>() {
            parse_envelope(v).map_err(|(_, m)| format!("Cloudreve загрузка части {idx}: {m}"))?;
        }
    }
    Ok(())
}

/// Creates the folder `name` inside `parent_rel` (v4 `PUT /file/create`).
pub fn mkdir(p: &CloudProfile, parent_rel: &str, name: &str) -> Result<(), String> {
    if use_dav(p)? {
        return webdav::mkdir(&dav_profile(p), parent_rel, name);
    }
    let parent = parent_rel.trim_matches('/');
    let rel = if parent.is_empty() { name.to_string() } else { format!("{parent}/{name}") };
    let body = json!({ "type": "folder", "uri": file_uri(&rel), "err_on_conflict": true });
    api(p, Method::Put, "/file/create", &[], Some(&body)).map(|_| ())
}

/// Renames an item within its folder (v4 `POST /file/rename`).
pub fn rename(p: &CloudProfile, entry: &RemoteEntry, new_name: &str) -> Result<(), String> {
    if use_dav(p)? {
        return webdav::rename(&dav_profile(p), &entry.rel_path, new_name);
    }
    let body = json!({ "uri": file_uri(&entry.rel_path), "new_name": new_name });
    api(p, Method::Post, "/file/rename", &[], Some(&body)).map(|_| ())
}

/// Server-side move into the folder `dest_dir` (v4 `POST /file/move`). The
/// API keeps the name, so a different `new_name` is [`crate::UNSUPPORTED`].
pub fn move_to(p: &CloudProfile, entry: &RemoteEntry, dest_dir: &str, new_name: &str) -> Result<(), String> {
    if use_dav(p)? {
        return webdav::move_to(&dav_profile(p), &entry.rel_path, dest_dir, new_name);
    }
    if new_name != entry.name {
        return Err(crate::UNSUPPORTED.into());
    }
    let body = json!({ "uris": [file_uri(&entry.rel_path)], "dst": file_uri(dest_dir), "copy": false });
    api(p, Method::Post, "/file/move", &[], Some(&body)).map(|_| ())
}

pub fn delete(p: &CloudProfile, entry: &RemoteEntry) -> Result<(), String> {
    if use_dav(p)? {
        return webdav::delete(&dav_profile(p), &entry.rel_path);
    }
    let body = json!({ "uris": [file_uri(&entry.rel_path)] });
    api(p, Method::Delete, "/file", &[], Some(&body)).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CloudKind;

    fn prof(ep: &str) -> CloudProfile {
        CloudProfile {
            id: "1".into(),
            name: "cr".into(),
            kind: CloudKind::Cloudreve,
            endpoint: ep.into(),
            username: "user@example.com".into(),
            secret: "pw".into(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        }
    }

    #[test]
    fn agents_are_reused_per_role() {
        assert!(std::ptr::eq(api_agent(), api_agent()));
        assert!(std::ptr::eq(transfer_agent(), transfer_agent()));
        assert!(!std::ptr::eq(api_agent(), transfer_agent()));
    }

    #[test]
    fn urls_and_uris() {
        assert_eq!(site_base(&prof("cloud.example.com/")), "https://cloud.example.com");
        assert_eq!(site_base(&prof("https://cloud.example.com/api/v4")), "https://cloud.example.com");
        assert_eq!(api_url(&prof("192.168.1.5:5212"), "/file"), "http://192.168.1.5:5212/api/v4/file");
        assert_eq!(file_uri(""), "cloudreve://my");
        assert_eq!(file_uri("/Docs/My file.txt"), "cloudreve://my/Docs/My%20file.txt");
    }

    #[test]
    fn envelope_ok_and_error() {
        let ok = parse_envelope(json!({"code":0,"data":{"a":1},"msg":""})).unwrap();
        assert_eq!(ok["a"], 1);
        let err = parse_envelope(json!({"code":40020,"msg":"Incorrect password or email address."})).unwrap_err();
        assert_eq!(err.0, 40020);
        assert!(err.1.contains("Incorrect"));
        assert_eq!(parse_envelope(json!({"code":401,"msg":"Login required"})).unwrap_err().0, 401);
    }

    #[test]
    fn login_response_tokens() {
        let v = json!({"code":0,"data":{"user":{"id":"abc","email":"user@example.com"},
            "token":{"access_token":"AT","refresh_token":"RT","access_expires":"2030-01-01T00:00:00Z","refresh_expires":"2030-02-01T00:00:00Z"}}});
        let t = parse_tokens(&parse_envelope(v).unwrap()).unwrap();
        assert_eq!(t, Tokens { access: "AT".into(), refresh: "RT".into() });
        assert!(parse_tokens(&json!({"token":{}})).is_err());
    }

    #[test]
    fn list_response() {
        let data = json!({
            "files":[
                {"type":1,"id":"f1","name":"Docs","path":"cloudreve://my/Docs","size":0,"created_at":"2024-05-01T12:00:00Z","updated_at":"2024-05-01T12:34:56Z"},
                {"type":0,"id":"f2","name":"a.txt","size":12,"updated_at":"2024-05-01T12:34:56+00:00"}],
            "parent":{"id":"root"},
            "pagination":{"page":0,"page_size":500,"is_cursor":false},
            "storage_policy":{"id":"pol1","name":"Default","type":"local","max_size":0}});
        let (e, pg, pol) = parse_list(data, "Docs").unwrap();
        assert_eq!(pol, "pol1");
        assert!(!pg.is_cursor);
        assert_eq!(e.len(), 2);
        assert!(e[0].is_dir && e[0].rel_path == "Docs/Docs");
        assert!(!e[1].is_dir && e[1].size == 12 && e[1].modified_unix == Some(1714566896));
        assert_eq!(e[1].remote_id.as_deref(), Some("f2"));
    }

    #[test]
    fn download_url_response() {
        let d = json!({"urls":[{"url":"https://dl.example.com/f?sign=x"}],"expires":"2030-01-01T00:00:00Z"});
        assert_eq!(parse_download_url(&d, "https://c.example.com").unwrap(), "https://dl.example.com/f?sign=x");
        let rel = json!({"urls":[{"url":"/f/dl?sign=x"}]});
        assert_eq!(parse_download_url(&rel, "https://c.example.com").unwrap(), "https://c.example.com/f/dl?sign=x");
        assert!(parse_download_url(&json!({"urls":[]}), "").is_err());
    }

    #[test]
    fn upload_session_response() {
        let d = json!({"session_id":"S1","chunk_size":26214400,"upload_urls":[],"credential":"",
            "expires":"2030-01-01T00:00:00Z","storage_policy":{"policy_type":"local","chunk_concurrency":1}});
        let s = parse_upload_session(&d).unwrap();
        assert_eq!(s.id, "S1");
        assert_eq!(s.chunk_size, 26214400);
        assert_eq!(s.policy_type, "local");
        assert!(!s.relay);
        assert!(parse_upload_session(&json!({})).is_err());
    }

    #[test]
    fn url_and_uri_normalization_edges() {
        assert_eq!(site_base(&prof("cloud.example.com/")), "https://cloud.example.com");
        assert_eq!(site_base(&prof("cloud.example.com/api/v4/")), "https://cloud.example.com");
        assert_eq!(site_base(&prof("HTTP://Nas.Local:5212/api/v4")), "HTTP://Nas.Local:5212");
        assert_eq!(site_base(&prof("127.0.0.1:5212/api/v4/")), "http://127.0.0.1:5212");
        assert_eq!(api_url(&prof("https://cloud.example.com/api/v4"), "/file"), "https://cloud.example.com/api/v4/file");
        assert_eq!(file_uri("/"), "cloudreve://my");
        assert_eq!(file_uri("///A//"), "cloudreve://my/A");
        assert_eq!(file_uri("/Документы/100% #?.txt"), "cloudreve://my/%D0%94%D0%BE%D0%BA%D1%83%D0%BC%D0%B5%D0%BD%D1%82%D1%8B/100%25%20%23%3F.txt");
        let p = prof("https://cloud.example.com/api/v4");
        assert!(!uses_webdav_endpoint(&p));
        assert!(uses_webdav_endpoint(&prof("https://cloud.example.com/dav")));
        let dav = dav_profile(&prof("https://cloud.example.com/"));
        assert_eq!(dav.endpoint, "https://cloud.example.com/dav");
        // An endpoint already carrying /dav is left as it is.
        assert_eq!(dav_profile(&prof("https://c.example/dav/")).endpoint, "https://c.example/dav/");
        assert_eq!(folderfox_name_of("/a/b/name.txt"), "name.txt");
        assert_eq!(folderfox_name_of("/"), "");
    }

    #[test]
    fn parser_edge_cases_and_special_names() {
        // Missing/non-numeric code is treated as an error; data defaults to null.
        assert_eq!(parse_envelope(json!({})).unwrap_err(), (-1, "код -1".into()));
        assert_eq!(parse_envelope(json!({"code":0})).unwrap(), Value::Null);
        assert_eq!(parse_envelope(json!({"code":7,"msg":"m","error":"e"})).unwrap_err(), (7, "m: e".into()));
        assert_eq!(parse_envelope(json!({"code":7,"error":"e"})).unwrap_err(), (7, "e".into()));
        assert!(parse_envelope(json!({"code":7,"msg":"m"})).unwrap_err().1 == "m");
        // Tokens can come without the nested "token" object; empty access fails.
        let t = parse_tokens(&json!({"access_token":"A","refresh_token":"R"})).unwrap();
        assert_eq!(t, Tokens { access: "A".into(), refresh: "R".into() });
        assert!(parse_tokens(&json!({"access_token":"","refresh_token":"R"})).is_err());
        // Listing tolerates missing optional fields and trims parent slashes.
        let (entries, pg, pol) = parse_list(
            json!({"files":[{"name":"пусто","type":0,"size":3},{"name":"dir//","type":1,"updated_at":"bad"}]}),
            "/Docs//",
        )
        .unwrap();
        assert_eq!((entries[0].rel_path.as_str(), entries[0].size), ("Docs/пусто", 3));
        assert!(entries[1].is_dir && entries[1].size == 0 && entries[1].modified_unix.is_none());
        assert_eq!(pol, "");
        assert!(!pg.is_cursor && pg.next_token.is_none());
        // Download URLs: absolute kept, absolute-path gets site, null/missing fails.
        assert_eq!(parse_download_url(&json!({"urls":[{"url":"https://dl.example/x"}]}), "https://s").unwrap(), "https://dl.example/x");
        assert_eq!(parse_download_url(&json!({"urls":[{"url":"/x"}]}), "https://s").unwrap(), "https://s/x");
        assert!(parse_download_url(&json!({"urls":[null,{"url":"/x"}]}), "https://s").is_err());
        assert!(parse_download_url(&json!({"urls":[{"url":null}]}), "https://s").is_err());
        assert!(parse_download_url(&json!({"urls":"nope"}), "https://s").is_err());
        // Upload session defaults: local policy, no relay, chunk size 0.
        let s = parse_upload_session(&json!({
            "session_id":"S","upload_urls":[1,"https://u"],"chunk_size":"big","storage_policy":{"relay":true}
        }))
        .unwrap();
        assert_eq!(
            (s.id.as_str(), s.chunk_size, s.policy_type.as_str(), s.relay, s.credential.as_str(), s.remote_urls.len()),
            ("S", 0, "local", true, "", 1)
        );
    }
}
