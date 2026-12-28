//! Self-hosted **Immich** REST API integration (`https://api.immich.app/introduction`).
//!
//! Supports both official authentication methods:
//! - **API Key** (`x-api-key: <key>`) when `username` is empty
//! - **Email + Password** (`POST /api/auth/login` -> `Authorization: Bearer <accessToken>`)
//!
//! Virtual directory layout:
//! - `/` -> `Albums`, `Favorites`, `Recent`
//! - `/Albums` -> owned + shared Immich albums (`GET /api/albums`)
//! - `/Albums/<album_id>` -> assets inside that album (`POST /api/search/metadata`
//!   with `albumIds`: newer servers no longer embed `assets` in `GET /api/albums/{id}`)
//! - `/Favorites` -> favorite assets (`POST /api/search/metadata`)
//! - `/Recent` -> newest assets (`POST /api/search/metadata`)

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use serde::Deserialize;

use crate::{CANCELLED, CloudProfile, MediaInfo, Op, Progress, ProgressReader, RemoteEntry, copy_with};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Album {
    id: String,
    album_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Asset {
    id: String,
    #[serde(default)]
    original_file_name: String,
    #[serde(default)]
    exif_info: Option<ExifInfo>,
    #[serde(default)]
    file_created_at: Option<String>,
    /// The clock where the photo was taken, written as UTC.
    #[serde(default)]
    local_date_time: Option<String>,
    /// "0:00:12.345678"; newer servers send milliseconds.
    #[serde(default)]
    duration: serde_json::Value,
    /// Newer servers: the size after rotation.
    #[serde(default)]
    width: Option<f64>,
    #[serde(default)]
    height: Option<f64>,
}

impl Asset {
    fn media(&self) -> MediaInfo {
        let side = |v: Option<f64>| v.filter(|v| *v >= 1. && *v < 1e6).map(|v| v as u32);
        let exif = self.exif_info.as_ref();
        let (mut width, mut height) =
            (side(exif.and_then(|e| e.exif_image_width)), side(exif.and_then(|e| e.exif_image_height)));
        // EXIF 5-8: the picture lies on its side in the file.
        if exif.and_then(|e| e.orientation.as_deref()).is_some_and(|o| matches!(o.trim(), "5" | "6" | "7" | "8")) {
            std::mem::swap(&mut width, &mut height);
        }
        if let (Some(w), Some(h)) = (side(self.width), side(self.height)) {
            (width, height) = (Some(w), Some(h));
        }
        MediaInfo {
            width: width.unwrap_or(0),
            height: height.unwrap_or(0),
            secs: duration_secs(&self.duration),
            local_unix: self.local_date_time.as_deref().and_then(crate::parse_rfc3339),
        }
    }
}

/// Seconds of a video; a photo has "0:00:00.00000", null or 0.
fn duration_secs(v: &serde_json::Value) -> Option<u32> {
    let secs = match v {
        serde_json::Value::Number(ms) => ms.as_f64()? / 1000.,
        serde_json::Value::String(s) => s.split(':').try_fold(0., |sum, part| Some(sum * 60. + part.parse::<f64>().ok()?))?,
        _ => return None,
    };
    (secs > 0. && secs < 1e7).then(|| (secs.round() as u32).max(1))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExifInfo {
    #[serde(default)]
    file_size_in_byte: Option<u64>,
    #[serde(default)]
    exif_image_width: Option<f64>,
    #[serde(default)]
    exif_image_height: Option<f64>,
    #[serde(default)]
    orientation: Option<String>,
}

#[derive(Deserialize)]
struct SearchResp {
    assets: SearchAssets,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchAssets {
    #[serde(default)]
    items: Vec<Asset>,
    /// Next page number as a string, `null` on the last page.
    #[serde(default)]
    next_page: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginResp {
    access_token: String,
}

enum Auth {
    ApiKey(String),
    Bearer(String),
}

static TOKEN_CACHE: OnceLock<Mutex<HashMap<(String, String), (String, String)>>> = OnceLock::new();

fn token_cache() -> &'static Mutex<HashMap<(String, String), (String, String)>> {
    TOKEN_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drops any cached bearer token for `p` (called when an account is edited or removed).
pub(crate) fn evict(p: &CloudProfile) {
    let base = api_base(p);
    let user = p.username.trim().to_string();
    token_cache().lock().unwrap_or_else(|e| e.into_inner()).remove(&(base, user));
}

/// Builds the HTTP agent. Certificate verification is on unless the profile
/// explicitly opted out (`insecure_tls`, for self-signed servers). One static
/// agent per config keeps its connection pool; verified and insecure variants
/// are never shared.
fn http_agent(p: &CloudProfile) -> &'static ureq::Agent {
    let global = Some(std::time::Duration::from_secs(30));
    if p.insecure_tls {
        static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
        AGENT.get_or_init(|| build_agent(true, global))
    } else {
        static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
        AGENT.get_or_init(|| build_agent(false, global))
    }
}

/// Agent for file transfers: no overall deadline (large files), only
/// per-phase and idle read/write timeouts.
fn transfer_agent(p: &CloudProfile) -> &'static ureq::Agent {
    if p.insecure_tls {
        static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
        AGENT.get_or_init(|| build_agent(true, None))
    } else {
        static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
        AGENT.get_or_init(|| build_agent(false, None))
    }
}

fn build_agent(insecure_tls: bool, global: Option<std::time::Duration>) -> ureq::Agent {
    crate::ensure_tls_provider();
    // Proxy env vars are read once when the static agent is first built.
    let tls = ureq::tls::TlsConfig::builder()
        .disable_verification(insecure_tls)
        .build();
    let mut builder = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(global)
        .timeout_connect(Some(crate::HTTP_CONNECT_TIMEOUT))
        .timeout_send_request(Some(crate::HTTP_SEND_REQUEST_TIMEOUT))
        .timeout_recv_response(Some(crate::HTTP_RESPONSE_TIMEOUT))
        .timeout_per_read(Some(crate::HTTP_IDLE_TIMEOUT))
        .timeout_per_write(Some(crate::HTTP_IDLE_TIMEOUT))
        .tls_config(tls);
    if global.is_some() {
        // Small API responses have a total body budget; transfers never do.
        builder = builder.timeout_recv_body(Some(crate::HTTP_API_BODY_TIMEOUT));
    }
    builder.build().into()
}

/// Normalizes an Immich endpoint to `<scheme>://<host>/api`.
/// Domains without a scheme or explicit port default to `https://` so HTTP->HTTPS
/// redirects never strip authentication headers; IPs, `localhost`, and explicit
/// `:port` addresses default to `http://`.
pub fn api_base(p: &CloudProfile) -> String {
    let with_scheme = crate::with_scheme(&p.endpoint);
    if with_scheme.ends_with("/api") {
        with_scheme
    } else {
        format!("{with_scheme}/api")
    }
}

fn login_bearer(agent: &ureq::Agent, base: &str, email: &str, password: &str) -> Result<String, String> {
    let body = serde_json::json!({
        "email": email,
        "password": password,
    });
    let mut resp = agent
        .post(&format!("{base}/auth/login"))
        .header("Accept", "application/json")
        .send_json(&body)
        .map_err(|e| format_immich_err("auth/login", base, &e))?;
    let data: LoginResp = resp
        .body_mut()
        .read_json()
        .map_err(|e| format!("Immich auth JSON error: {e}"))?;
    if data.access_token.is_empty() {
        return Err("Immich auth/login не вернул accessToken".into());
    }
    Ok(data.access_token)
}

fn resolve_auth(agent: &ureq::Agent, p: &CloudProfile, base: &str, force_refresh: bool) -> Result<Auth, String> {
    let user = p.username.trim();
    let secret = p.secret.trim();
    if secret.is_empty() {
        return Err("Укажите API-ключ (или Email + Пароль) для Immich".into());
    }
    if user.is_empty() {
        let key = secret.strip_prefix("Bearer ").unwrap_or(secret).trim();
        return Ok(Auth::ApiKey(key.to_string()));
    }
    let cache_key = (base.to_string(), user.to_string());
    if !force_refresh
        && let Some((cached_secret, tok)) =
            token_cache().lock().unwrap_or_else(|e| e.into_inner()).get(&cache_key).cloned()
        && cached_secret == secret
    {
        return Ok(Auth::Bearer(tok));
    }
    let tok = login_bearer(agent, base, user, secret)?;
    token_cache().lock().unwrap_or_else(|e| e.into_inner()).insert(cache_key, (secret.to_string(), tok.clone()));
    Ok(Auth::Bearer(tok))
}

fn apply_auth_get(
    req: ureq::RequestBuilder<ureq::typestate::WithoutBody>,
    auth: &Auth,
) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
    match auth {
        Auth::ApiKey(k) => req.header("x-api-key", k),
        Auth::Bearer(t) => req.header("Authorization", &format!("Bearer {t}")),
    }
}

fn apply_auth_post(
    req: ureq::RequestBuilder<ureq::typestate::WithBody>,
    auth: &Auth,
) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
    match auth {
        Auth::ApiKey(k) => req.header("x-api-key", k),
        Auth::Bearer(t) => req.header("Authorization", &format!("Bearer {t}")),
    }
}

fn is_401(err: &ureq::Error) -> bool {
    matches!(err, ureq::Error::StatusCode(401))
}

fn format_immich_err(op: &str, base: &str, err: &ureq::Error) -> String {
    if is_401(err) {
        format!(
            "Immich 401 Unauthorized ({base}/{op}) — проверьте API-ключ (Настройки Immich → API Keys, права album.read / asset.read) или введите Email + Пароль"
        )
    } else {
        format!("Immich {op} ({base}): {err}")
    }
}

fn get_json<T: for<'de> Deserialize<'de>>(p: &CloudProfile, base: &str, path: &str) -> Result<T, String> {
    let agent = http_agent(p);
    let url = format!("{base}/{path}");
    let auth = resolve_auth(&agent, p, base, false)?;
    let call = |a: &Auth| {
        apply_auth_get(agent.get(&url).header("Accept", "application/json"), a).call()
    };
    let mut resp = match call(&auth) {
        Ok(r) => r,
        Err(e) if is_401(&e) && !p.username.trim().is_empty() => {
            let fresh = resolve_auth(&agent, p, base, true)?;
            call(&fresh).map_err(|e2| format_immich_err(path, base, &e2))?
        }
        Err(e) => return Err(format_immich_err(path, base, &e)),
    };
    resp.body_mut()
        .read_json()
        .map_err(|e| format!("Immich JSON ({path}): {e}"))
}

fn post_json<T: for<'de> Deserialize<'de>>(
    p: &CloudProfile,
    base: &str,
    path: &str,
    body: &serde_json::Value,
) -> Result<T, String> {
    let agent = http_agent(p);
    let url = format!("{base}/{path}");
    let auth = resolve_auth(&agent, p, base, false)?;
    let call = |a: &Auth| {
        apply_auth_post(agent.post(&url).header("Accept", "application/json"), a).send_json(body)
    };
    let mut resp = match call(&auth) {
        Ok(r) => r,
        Err(e) if is_401(&e) && !p.username.trim().is_empty() => {
            let fresh = resolve_auth(&agent, p, base, true)?;
            call(&fresh).map_err(|e2| format_immich_err(path, base, &e2))?
        }
        Err(e) => return Err(format_immich_err(path, base, &e)),
    };
    resp.body_mut()
        .read_json()
        .map_err(|e| format!("Immich JSON ({path}): {e}"))
}

pub fn list(p: &CloudProfile, rel_path: &str) -> Result<Vec<RemoteEntry>, String> {
    let rel = rel_path.trim_matches('/');
    if rel.is_empty() {
        return Ok(vec![
            dir_entry(ALL_PHOTOS, ALL_PHOTOS),
            dir_entry("Albums", "Albums"),
            dir_entry("Favorites", "Favorites"),
            dir_entry("Recent", "Recent"),
        ]);
    }
    let base = api_base(p);
    if rel == "Albums" {
        return Ok(albums(p, &base)?
            .into_iter()
            .map(|(name, id)| RemoteEntry {
                rel_path: format!("Albums/{name}"),
                name,
                is_dir: true,
                size: 0,
                modified_unix: None,
                remote_id: Some(id),
                thumbnail_url: None,
                parent_id: None,
                media: None,
            })
            .collect());
    }
    if let Some(album_name) = rel.strip_prefix("Albums/") {
        let album_id = resolve_album(p, &base, album_name, None)?;
        let assets = search_all(p, &base, |page| album_search_body(&album_id, page), 100)?;
        return Ok(assets_to_entries(&base, rel, Some(&album_id), assets));
    }
    if rel == "Favorites" {
        let assets = search_all(p, &base, favorites_search_body, 100)?;
        return Ok(assets_to_entries(&base, rel, None, assets));
    }
    if rel == ALL_PHOTOS {
        let assets = search_all(p, &base, all_search_body, 1000)?;
        return Ok(assets_to_entries(&base, rel, None, assets));
    }
    if rel == "Recent" {
        let (assets, _) = search_page(p, &base, &recent_search_body(1))?;
        return Ok(assets_to_entries(&base, rel, None, assets));
    }
    Ok(Vec::new())
}

const SEARCH_PAGE_SIZE: u32 = 1000;

/// The whole library, newest first, as on Immich's own main page: a new
/// photo is here even when it is in no album.
pub const ALL_PHOTOS: &str = "All photos";

fn all_search_body(page: u32) -> serde_json::Value {
    serde_json::json!({ "withExif": true, "order": "desc", "size": SEARCH_PAGE_SIZE, "page": page })
}

fn album_search_body(album_id: &str, page: u32) -> serde_json::Value {
    serde_json::json!({
        "albumIds": [album_id], "withExif": true, "order": "desc",
        "size": SEARCH_PAGE_SIZE, "page": page,
    })
}

fn favorites_search_body(page: u32) -> serde_json::Value {
    serde_json::json!({
        "isFavorite": true, "withExif": true, "order": "desc",
        "size": SEARCH_PAGE_SIZE, "page": page,
    })
}

fn recent_search_body(page: u32) -> serde_json::Value {
    serde_json::json!({ "withExif": true, "order": "desc", "size": 250, "page": page })
}

/// One `POST /search/metadata` page -> (assets, next page number).
fn search_page(p: &CloudProfile, base: &str, body: &serde_json::Value) -> Result<(Vec<Asset>, Option<u32>), String> {
    let data: SearchResp = post_json(p, base, "search/metadata", body)?;
    let next = data.assets.next_page.as_deref().and_then(|s| s.parse().ok());
    Ok((data.assets.items, next))
}

fn search_all(
    p: &CloudProfile,
    base: &str,
    body: impl Fn(u32) -> serde_json::Value,
    max_pages: u32,
) -> Result<Vec<Asset>, String> {
    let mut all = Vec::new();
    let mut page = 1;
    for _ in 0..max_pages {
        let (items, next) = search_page(p, base, &body(page))?;
        all.extend(items);
        match next {
            Some(n) if n > page => page = n,
            _ => break,
        }
    }
    Ok(all)
}

fn dir_entry(name: &str, rel: &str) -> RemoteEntry {
    RemoteEntry {
        name: name.into(),
        rel_path: rel.into(),
        is_dir: true,
        size: 0,
        modified_unix: None,
        remote_id: None,
        thumbnail_url: None,
        parent_id: None,
        media: None,
    }
}

/// Makes names unique within one folder: later duplicates become
/// `name (2).ext`, so every item has its own path. Slashes are replaced.
fn dedupe(name: &str, seen: &mut HashMap<String, u32>) -> String {
    let name = name.replace(['/', '\\'], "_");
    let n = seen.entry(name.clone()).or_insert(0);
    *n += 1;
    if *n == 1 {
        return name;
    }
    let count = *n;
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name.as_str(), ""),
    };
    let fresh = format!("{stem} ({count}){ext}");
    seen.insert(fresh.clone(), 1);
    fresh
}

/// Display names for `(raw name, id)` pairs: unique, and independent of the
/// order the server lists them in (duplicates are numbered by id).
fn stable_names(items: &[(String, String)]) -> Vec<String> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| items[a].0.cmp(&items[b].0).then_with(|| items[a].1.cmp(&items[b].1)));
    let mut seen = HashMap::new();
    let mut out = vec![String::new(); items.len()];
    for i in order {
        out[i] = dedupe(&items[i].0, &mut seen);
    }
    out
}

/// `(display name, id, raw name)` of every album; display names are unique
/// and usable as path segments.
fn albums_full(p: &CloudProfile, base: &str) -> Result<Vec<(String, String, String)>, String> {
    let list: Vec<Album> = get_json(p, base, "albums")?;
    let pairs: Vec<(String, String)> = list.into_iter().map(|a| (a.album_name, a.id)).collect();
    let names = stable_names(&pairs);
    Ok(names.into_iter().zip(pairs).map(|(n, (raw, id))| (n, id, raw)).collect())
}

/// `(name, id)` of every album.
fn albums(p: &CloudProfile, base: &str) -> Result<Vec<(String, String)>, String> {
    Ok(albums_full(p, base)?.into_iter().map(|(n, id, _)| (n, id)).collect())
}

/// Picks the album called `name` from `list`. With `expected` (the id seen
/// when the folder was listed) it must still be that very album; without it
/// the name must belong to exactly one album.
fn pick_album(list: &[(String, String, String)], name: &str, expected: Option<&str>) -> Result<String, String> {
    let Some((_, id, raw)) = list.iter().find(|(n, _, _)| n == name) else {
        return Err(format!("Immich: альбом не найден: {name}"));
    };
    match expected {
        Some(want) if want == id => Ok(id.clone()),
        Some(_) => Err(format!("Immich: альбом «{name}» изменился на сервере, обновите папку")),
        None if list.iter().filter(|(_, _, r)| r == raw).count() > 1 => {
            Err(format!("Immich: имя альбома «{name}» неоднозначно, обновите папку"))
        }
        None => Ok(id.clone()),
    }
}

fn resolve_album(p: &CloudProfile, base: &str, name: &str, expected: Option<&str>) -> Result<String, String> {
    pick_album(&albums_full(p, base)?, name, expected)
}

fn assets_to_entries(base: &str, parent_rel: &str, parent_id: Option<&str>, assets: Vec<Asset>) -> Vec<RemoteEntry> {
    let pairs: Vec<(String, String)> = assets
        .iter()
        .map(|a| (if a.original_file_name.is_empty() { a.id.clone() } else { a.original_file_name.clone() }, a.id.clone()))
        .collect();
    let names = stable_names(&pairs);
    assets
        .into_iter()
        .zip(names)
        .map(|(a, name)| {
            let media = Some(a.media());
            let size = a.exif_info.and_then(|e| e.file_size_in_byte).unwrap_or(0);
            let thumb = format!("{base}/assets/{}/thumbnail", a.id);
            let modified = a.file_created_at.as_deref().and_then(crate::parse_rfc3339);
            RemoteEntry {
                rel_path: format!("{parent_rel}/{name}"),
                name,
                is_dir: false,
                size,
                modified_unix: modified,
                remote_id: Some(a.id),
                thumbnail_url: Some(thumb),
                parent_id: parent_id.map(str::to_string),
                media,
            }
        })
        .collect()
}

pub fn download(p: &CloudProfile, entry: &RemoteEntry, dest: &Path, progress: &dyn Progress) -> Result<(), String> {
    let id = entry
        .remote_id
        .as_deref()
        .ok_or("Неизвестный ID файла Immich")?;
    let agent = transfer_agent(p);
    let base = api_base(p);
    let url = format!("{base}/assets/{id}/original");
    let auth = resolve_auth(&agent, p, &base, false)?;
    let mut resp = apply_auth_get(agent.get(&url), &auth)
        .call()
        .map_err(|e| format_immich_err("download", &base, &e))?;
    if !resp.status().is_success() {
        return Err(format_immich_err(
            "download",
            &base,
            &ureq::Error::StatusCode(resp.status().as_u16()),
        ));
    }
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let (mut out, guard) = crate::ExclusivePart::create(dest)?;
    copy_with(&mut resp.body_mut().as_reader(), &mut out, progress)?;
    guard.keep();
    Ok(())
}

/// Downloads the small preview of an asset (its `thumbnail_url`) to `dest`.
/// Uses the short-timeout agent and the same auth as the other calls; the
/// URL must belong to this server (credentials are never sent elsewhere).
pub fn download_thumbnail(p: &CloudProfile, entry: &RemoteEntry, dest: &Path) -> Result<(), String> {
    let agent = http_agent(p);
    let base = api_base(p);
    let url = entry.thumbnail_url.as_deref().ok_or("У файла нет миниатюры")?;
    if !thumbnail_url_ok(&base, url) {
        return Err("Адрес миниатюры не принадлежит серверу Immich".into());
    }
    let auth = resolve_auth(&agent, p, &base, false)?;
    let mut resp = apply_auth_get(agent.get(url), &auth)
        .call()
        .map_err(|e| format_immich_err("thumbnail", &base, &e))?;
    if !resp.status().is_success() {
        return Err(format_immich_err(
            "thumbnail",
            &base,
            &ureq::Error::StatusCode(resp.status().as_u16()),
        ));
    }
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Read as _;
    let (mut out, guard) = crate::ExclusivePart::create(dest)?;
    let copied = std::io::copy(&mut resp.body_mut().as_reader().take(THUMB_MAX + 1), &mut out).map_err(|e| e.to_string())?;
    if copied > THUMB_MAX {
        return Err(crate::TOO_LARGE.into());
    }
    guard.keep();
    Ok(())
}

/// A thumbnail is at most this large (a preview, never a full photo).
const THUMB_MAX: u64 = 8 << 20;

/// The thumbnail address must start with the API base of the profile.
fn thumbnail_url_ok(base: &str, url: &str) -> bool {
    url.strip_prefix(base).is_some_and(|rest| rest.starts_with('/'))
}

#[derive(Deserialize)]
struct Created {
    id: String,
}

/// Uploads `src` as a new asset (streamed), then files it into the album or
/// marks it a favorite according to `remote_dir`.
pub fn put(p: &CloudProfile, src: &Path, remote_dir: &str, name: &str, dest_id: Option<&str>, progress: &dyn Progress) -> Result<(), String> {
    use std::io::Read as _;
    let dir = remote_dir.trim_matches('/');
    let base = api_base(p);
    let album = match dir.strip_prefix("Albums/") {
        Some(album_name) => Some(resolve_album(p, &base, album_name, dest_id)?),
        None => None,
    };
    let file = std::fs::File::open(src).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (boundary, head, tail) = upload_frame(name, meta.len(), mtime);
    let total = head.len() as u64 + meta.len() + tail.len() as u64;
    let mut body = ProgressReader::new(std::io::Cursor::new(head).chain(file).chain(std::io::Cursor::new(tail)), progress);

    let agent = transfer_agent(p);
    let url = format!("{base}/assets");
    let auth = resolve_auth(&agent, p, &base, false)?;
    let sent = apply_auth_post(
        agent
            .post(&url)
            .header("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
            .header("Content-Length", total.to_string())
            .header("Accept", "application/json"),
        &auth,
    )
    .send(ureq::SendBody::from_reader(&mut body));
    let mut resp = match sent {
        Ok(r) => r,
        Err(_) if progress.cancelled() => return Err(CANCELLED.into()),
        Err(e) => return Err(format_immich_err("upload", &base, &e)),
    };
    let created: Created = resp.body_mut().read_json().map_err(|e| format!("Immich JSON (upload): {e}"))?;
    if let Some(album_id) = album {
        call_json(p, &base, "PUT", &format!("albums/{album_id}/assets"), &serde_json::json!({ "ids": [created.id] }))?;
    } else if dir == "Favorites" {
        call_json(p, &base, "PUT", "assets", &serde_json::json!({ "ids": [created.id], "isFavorite": true }))?;
    }
    Ok(())
}

/// JSON request with any method; an empty answer gives `Null`.
fn call_json(p: &CloudProfile, base: &str, method: &str, path: &str, body: &serde_json::Value) -> Result<serde_json::Value, String> {
    let agent = http_agent(p);
    let url = format!("{base}/{path}");
    let run = |a: &Auth| match method {
        "PUT" => apply_auth_post(agent.put(&url).header("Accept", "application/json"), a).send_json(body),
        "PATCH" => apply_auth_post(agent.patch(&url).header("Accept", "application/json"), a).send_json(body),
        "DELETE" => {
            apply_auth_post(agent.delete(&url).force_send_body().header("Accept", "application/json"), a).send_json(body)
        }
        _ => apply_auth_post(agent.post(&url).header("Accept", "application/json"), a).send_json(body),
    };
    let auth = resolve_auth(&agent, p, base, false)?;
    let mut resp = match run(&auth) {
        Ok(r) => r,
        Err(e) if is_401(&e) && !p.username.trim().is_empty() => {
            let fresh = resolve_auth(&agent, p, base, true)?;
            run(&fresh).map_err(|e2| format_immich_err(path, base, &e2))?
        }
        Err(e) => return Err(format_immich_err(path, base, &e)),
    };
    let text = resp.body_mut().read_to_string().map_err(|e| format!("Immich ({path}): {e}"))?;
    if text.trim().is_empty() {
        return Ok(serde_json::Value::Null);
    }
    serde_json::from_str(&text).map_err(|e| format!("Immich JSON ({path}): {e}"))
}

fn segments(rel: &str) -> Vec<&str> {
    rel.split('/').filter(|s| !s.is_empty()).collect()
}

/// What Immich lets each action do at a place (see [`crate::supports`]).
pub fn supports(op: Op, rel_path: &str) -> bool {
    let seg = segments(rel_path);
    matches!(
        (op, seg.as_slice()),
        (Op::Upload, [ALL_PHOTOS | "Recent" | "Favorites"] | ["Albums", _])
            | (Op::Mkdir, ["Albums"])
            | (Op::Rename, ["Albums", _])
            | (Op::Delete, ["Albums", _] | ["Albums", _, _] | ["Favorites" | "Recent" | ALL_PHOTOS, _])
    )
}

/// Shows a photo in `dest_dir` too: adds it to the album or marks it a favorite.
pub fn link(p: &CloudProfile, entry: &RemoteEntry, dest_dir: &str, dest_id: Option<&str>) -> Result<(), String> {
    let base = api_base(p);
    let id = entry.remote_id.as_deref().ok_or("Неизвестный ID Immich")?;
    let seg = segments(dest_dir);
    match seg.as_slice() {
        ["Albums", album] => {
            let album_id = resolve_album(p, &base, album, dest_id)?;
            call_json(p, &base, "PUT", &format!("albums/{album_id}/assets"), &serde_json::json!({ "ids": [id] })).map(|_| ())
        }
        ["Favorites"] => call_json(p, &base, "PUT", "assets", &serde_json::json!({ "ids": [id], "isFavorite": true })).map(|_| ()),
        // Every photo is there already.
        ["Recent" | ALL_PHOTOS] => Ok(()),
        _ => Err(crate::UNSUPPORTED.into()),
    }
}

/// Takes a photo out of the folder it was listed in, never to the trash.
pub fn unlink(p: &CloudProfile, entry: &RemoteEntry) -> Result<(), String> {
    let base = api_base(p);
    let id = entry.remote_id.as_deref().ok_or("Неизвестный ID Immich")?;
    match segments(&entry.rel_path).as_slice() {
        ["Albums", _, _] => {
            let album_id = entry.parent_id.as_deref().ok_or("Immich: неизвестный ID альбома, обновите папку")?;
            call_json(p, &base, "DELETE", &format!("albums/{album_id}/assets"), &serde_json::json!({ "ids": [id] })).map(|_| ())
        }
        ["Favorites", _] => call_json(p, &base, "PUT", "assets", &serde_json::json!({ "ids": [id], "isFavorite": false })).map(|_| ()),
        // `Recent` and `All photos` are not places a photo can leave.
        _ => Ok(()),
    }
}

/// Creates an album named `name` (only inside `Albums`).
pub fn mkdir(p: &CloudProfile, _parent_rel: &str, name: &str) -> Result<(), String> {
    let base = api_base(p);
    call_json(p, &base, "POST", "albums", &serde_json::json!({ "albumName": name })).map(|_| ())
}

/// Renames an album.
pub fn rename(p: &CloudProfile, entry: &RemoteEntry, new_name: &str) -> Result<(), String> {
    let base = api_base(p);
    let id = entry.remote_id.as_deref().ok_or("Неизвестный ID альбома Immich")?;
    call_json(p, &base, "PATCH", &format!("albums/{id}"), &serde_json::json!({ "albumName": new_name })).map(|_| ())
}

/// Deletes an album (its photos stay), takes a photo out of its album, or
/// moves a photo of `Favorites`/`Recent`/`All photos` to the Immich trash.
pub fn delete(p: &CloudProfile, entry: &RemoteEntry) -> Result<(), String> {
    let base = api_base(p);
    let id = entry.remote_id.as_deref().ok_or("Неизвестный ID Immich")?;
    let seg = segments(&entry.rel_path);
    match seg.as_slice() {
        ["Albums", _] => call_json(p, &base, "DELETE", &format!("albums/{id}"), &serde_json::json!({})),
        ["Albums", _, _] => {
            let album_id = entry.parent_id.as_deref().ok_or("Immich: неизвестный ID альбома, обновите папку")?;
            call_json(p, &base, "DELETE", &format!("albums/{album_id}/assets"), &serde_json::json!({ "ids": [id] }))
        }
        _ => call_json(p, &base, "DELETE", "assets", &serde_json::json!({ "ids": [id], "force": false })),
    }
    .map(|_| ())
}

/// ISO 8601 UTC timestamp (`2024-05-01T12:34:56.000Z`) for unix seconds.
fn iso_utc(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Builds the `POST /assets` multipart frame around the file bytes:
/// `(boundary, head, tail)`. Required by current servers: `assetData`,
/// `fileCreatedAt`, `fileModifiedAt`; `deviceAssetId`/`deviceId` are still
/// required by older servers and ignored by newer ones.
fn upload_frame(name: &str, size: u64, mtime: i64) -> (String, Vec<u8>, Vec<u8>) {
    let boundary = "----FolderFoxImmichBoundary7MA4YWxkTrZu0gW".to_string();
    let ts = iso_utc(mtime);
    let safe_name = name.replace(['"', '\r', '\n'], "_");
    let mut head = Vec::with_capacity(1024);
    for (k, v) in [
        ("deviceAssetId", format!("folderfox-{safe_name}-{size}-{mtime}")),
        ("deviceId", "folderfox".to_string()),
        ("fileCreatedAt", ts.clone()),
        ("fileModifiedAt", ts),
        ("filename", safe_name.clone()),
    ] {
        head.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes(),
        );
    }
    head.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"assetData\"; filename=\"{safe_name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    let tail = format!("\r\n--{boundary}--\r\n").into_bytes();
    (boundary, head, tail)
}

#[cfg(test)]
mod tests {
    #[test]
    fn thumbnail_url_must_stay_on_the_server() {
        let base = "https://i.example.com/api";
        assert!(thumbnail_url_ok(base, "https://i.example.com/api/assets/a1/thumbnail"));
        assert!(!thumbnail_url_ok(base, "https://evil.example.com/api/assets/a1/thumbnail"));
        assert!(!thumbnail_url_ok(base, "https://i.example.com/apix/assets"));
    }

    use super::*;
    use crate::CloudKind;

    fn prof(ep: &str) -> CloudProfile {
        CloudProfile {
            id: "1".into(),
            name: "imm".into(),
            kind: CloudKind::Immich,
            endpoint: ep.into(),
            username: String::new(),
            secret: "k".into(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        }
    }

    #[test]
    fn search_bodies_use_page_and_album_ids() {
        let b = album_search_body("11111111-1111-4111-8111-111111111111", 2);
        assert_eq!(b["albumIds"][0], "11111111-1111-4111-8111-111111111111");
        assert_eq!(b["page"], 2);
        assert_eq!(b["withExif"], true);
        assert_eq!(favorites_search_body(1)["isFavorite"], true);
        assert!(recent_search_body(1).get("isFavorite").is_none());
        assert_eq!(all_search_body(3)["page"], 3);
        assert!(all_search_body(1).get("albumIds").is_none());
    }

    #[test]
    fn search_response_parsing() {
        let j = r#"{"albums":{"total":0,"count":0,"items":[],"facets":[]},
          "assets":{"total":1,"count":1,"nextPage":"2","facets":[],"items":[
            {"id":"a1","originalFileName":"IMG_1.jpg","fileCreatedAt":"2024-05-01T12:34:56.000Z",
             "type":"IMAGE","exifInfo":{"fileSizeInByte":2048}}]}}"#;
        let r: SearchResp = serde_json::from_str(j).unwrap();
        assert_eq!(r.assets.next_page.as_deref(), Some("2"));
        let e = assets_to_entries("https://i.example.com/api", "Albums/x", Some("alb"), r.assets.items);
        assert_eq!(e[0].name, "IMG_1.jpg");
        assert_eq!(e[0].size, 2048);
        assert_eq!(e[0].rel_path, "Albums/x/IMG_1.jpg");
        assert_eq!(e[0].modified_unix, Some(1714566896));
        assert_eq!(e[0].thumbnail_url.as_deref(), Some("https://i.example.com/api/assets/a1/thumbnail"));
        let last: SearchResp = serde_json::from_str(r#"{"assets":{"items":[],"nextPage":null}}"#).unwrap();
        assert!(last.assets.next_page.is_none());
    }

    #[test]
    fn media_of_photos_and_videos() {
        let media = |json: &str| serde_json::from_str::<Asset>(json).unwrap().media();
        let m = media(
            r#"{"id":"a","duration":"0:01:12.500","localDateTime":"2024-05-01T23:30:00.000Z",
                "exifInfo":{"exifImageWidth":4000,"exifImageHeight":3000,"orientation":"6"}}"#,
        );
        assert_eq!((m.width, m.height, m.secs), (3000, 4000, Some(73)));
        assert_eq!(m.local_unix, crate::parse_rfc3339("2024-05-01T23:30:00Z"));
        assert_eq!(m.aspect(), Some(0.75));
        let m = media(r#"{"id":"b","duration":34000,"width":1920,"height":1080,"exifInfo":{"orientation":"6"}}"#);
        assert_eq!((m.width, m.height, m.secs), (1920, 1080, Some(34)));
        let m = media(r#"{"id":"c","duration":"0:00:00.00000","width":null,"exifInfo":null}"#);
        assert_eq!((m.aspect(), m.secs), (None, None));
    }

    #[test]
    fn albums_and_login_parsing() {
        let a: Vec<Album> = serde_json::from_str(
            r#"[{"id":"x","albumName":"Trip","assetCount":3,"shared":false,"hasSharedLink":false}]"#,
        )
        .unwrap();
        assert_eq!(a[0].album_name, "Trip");
        let l: LoginResp = serde_json::from_str(
            r#"{"accessToken":"tok","userId":"u","userEmail":"a@example.com","name":"n","isAdmin":false}"#,
        )
        .unwrap();
        assert_eq!(l.access_token, "tok");
    }

    #[test]
    fn upload_body_has_required_fields() {
        assert_eq!(iso_utc(1714566896), "2024-05-01T12:34:56.000Z");
        let (b, head, tail) = upload_frame("a\"b.jpg", 4, 1714566896);
        let mut body = head;
        body.extend_from_slice(b"DATA");
        body.extend_from_slice(&tail);
        let text = String::from_utf8_lossy(&body).to_string();
        for k in ["assetData", "fileCreatedAt", "fileModifiedAt", "deviceAssetId", "deviceId", "filename"] {
            assert!(text.contains(&format!("name=\"{k}\"")), "{k}");
        }
        assert!(text.contains("2024-05-01T12:34:56.000Z"));
        assert!(text.contains("filename=\"a_b.jpg\""));
        assert!(text.ends_with(&format!("--{b}--\r\n")));
    }

    #[test]
    fn all_photos_takes_uploads_and_deletes() {
        assert!(supports(Op::Upload, "All photos"));
        assert!(supports(Op::Delete, "All photos/a.jpg"));
        assert!(!supports(Op::Delete, "All photos"));
        assert!(!supports(Op::Rename, "All photos"));
    }

    #[test]
    fn duplicate_names_do_not_depend_on_listing_order() {
        let a = vec![("x.jpg".to_string(), "id2".to_string()), ("x.jpg".to_string(), "id1".to_string())];
        let b = vec![("x.jpg".to_string(), "id1".to_string()), ("x.jpg".to_string(), "id2".to_string())];
        assert_eq!(stable_names(&a), ["x (2).jpg", "x.jpg"]);
        assert_eq!(stable_names(&b), ["x.jpg", "x (2).jpg"]);
    }

    #[test]
    fn album_pick_refuses_changed_or_ambiguous() {
        let l = |v: &[(&str, &str, &str)]| v.iter().map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string())).collect::<Vec<_>>();
        let uniq = l(&[("Trip", "a1", "Trip")]);
        assert_eq!(pick_album(&uniq, "Trip", None).unwrap(), "a1");
        assert_eq!(pick_album(&uniq, "Trip", Some("a1")).unwrap(), "a1");
        assert!(pick_album(&uniq, "Trip", Some("zz")).is_err());
        assert!(pick_album(&uniq, "Nope", None).is_err());
        let dup = l(&[("Trip", "a1", "Trip"), ("Trip (2)", "a2", "Trip")]);
        assert!(pick_album(&dup, "Trip", None).is_err());
        assert_eq!(pick_album(&dup, "Trip (2)", Some("a2")).unwrap(), "a2");
    }

    #[test]
    fn duplicate_names_get_suffixes() {
        let mut seen = HashMap::new();
        assert_eq!(dedupe("a.jpg", &mut seen), "a.jpg");
        assert_eq!(dedupe("a.jpg", &mut seen), "a (2).jpg");
        assert_eq!(dedupe("a.jpg", &mut seen), "a (3).jpg");
        assert_eq!(dedupe("x/y", &mut seen), "x_y");
        assert_eq!(dedupe("Trip", &mut seen), "Trip");
        assert_eq!(dedupe("Trip", &mut seen), "Trip (2)");
    }

    #[test]
    fn path_virtual_folders_and_names_edges() {
        assert!(segments("").is_empty());
        assert!(segments("///").is_empty());
        assert_eq!(segments("/Albums//Trip/"), ["Albums", "Trip"]);
        assert_eq!(segments("a/b/c"), ["a", "b", "c"]);
        assert!(supports(Op::Upload, "/Albums//Trip/"));
        assert!(!supports(Op::Upload, "Albums"));
        assert!(supports(Op::Mkdir, "Albums/"));
        assert!(supports(Op::Delete, "/Favorites/a.jpg/"));
        assert!(!supports(Op::Rename, "Albums"));
        assert!(!supports(Op::Delete, "Albums"));
        assert_eq!(api_base(&prof("[::1]:2283")), "http://[::1]:2283/api");
        assert_eq!(api_base(&prof("HTTP://Imm.Local:2283/")), "HTTP://Imm.Local:2283/api");
    }

    #[test]
    fn media_and_duration_boundaries() {
        let d = |v: serde_json::Value| duration_secs(&v);
        assert_eq!(d(serde_json::json!(0)), None);
        assert_eq!(d(serde_json::json!(-1000)), None);
        assert_eq!(d(serde_json::json!(1)), Some(1));
        assert_eq!(d(serde_json::json!(34000)), Some(34));
        assert_eq!(d(serde_json::json!(10_000_000_000u64)), None);
        assert_eq!(d(serde_json::json!("0:00:00.00000")), None);
        assert_eq!(d(serde_json::json!("0:00:12.345678")), Some(12));
        assert_eq!(d(serde_json::json!("0:01")), Some(1));
        assert_eq!(d(serde_json::json!("1:2:3.5")), Some(3724));
        for bad in [serde_json::json!(""), serde_json::json!("bad"), serde_json::json!("1:bad"), serde_json::json!(null), serde_json::json!(true)] {
            assert_eq!(d(bad), None);
        }
        let media = |json: &str| serde_json::from_str::<Asset>(json).unwrap().media();
        // Zero/negative/absurd EXIF sides are ignored, rotation still picks real side.
        let m = media(r#"{"id":"x","exifInfo":{"exifImageWidth":0,"exifImageHeight":4096,"orientation":" 6 "}}"#);
        assert_eq!((m.width, m.height), (4096, 0));
        let m = media(r#"{"id":"x","exifInfo":{"exifImageWidth":1e8,"exifImageHeight":-5,"orientation":"1"}}"#);
        assert_eq!((m.width, m.height), (0, 0));
        // Explicit width/height override EXIF.
        let m = media(r#"{"id":"x","width":640,"height":480,"exifInfo":{"exifImageWidth":4000,"exifImageHeight":3000}}"#);
        assert_eq!((m.width, m.height), (640, 480));
    }

    #[test]
    fn iso_time_upload_names_and_thumbnail_url_edges() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc(-1), "1969-12-31T23:59:59.000Z");
        assert_eq!(iso_utc(1714566896), "2024-05-01T12:34:56.000Z");
        let (_, head, _) = upload_frame("a\r\nb\"c.jpg", 1, 0);
        let head = String::from_utf8_lossy(&head);
        assert!(head.contains("filename=\"a__b_c.jpg\""), "{head}");
        let (_, empty, _) = upload_frame("", 0, 0);
        assert!(String::from_utf8_lossy(&empty).contains("deviceAssetId"));
        assert!(thumbnail_url_ok("https://i.example.com/api", "https://i.example.com/api/assets/a/thumbnail?x=1"));
        assert!(thumbnail_url_ok("https://i.example.com/api", "https://i.example.com/api/x"));
        assert!(!thumbnail_url_ok("https://i.example.com/api", "https://i.example.com/api"));
        assert!(!thumbnail_url_ok("https://i.example.com/api", "https://i.example.com/api-evil/x"));
        assert!(!thumbnail_url_ok("https://i.example.com/api", "http://i.example.com/api/x"));
        assert!(!thumbnail_url_ok("https://i.example.com/api", "//i.example.com/api/x"));
    }

    #[test]
    fn api_base_prefers_https_for_domains_and_http_for_local() {
        assert_eq!(api_base(&prof("imm.example.dev")), "https://imm.example.dev/api");
        assert_eq!(api_base(&prof("https://imm.example.dev/api/")), "https://imm.example.dev/api");
        assert_eq!(api_base(&prof("192.168.1.50:2283")), "http://192.168.1.50:2283/api");
        assert_eq!(api_base(&prof("localhost:2283")), "http://localhost:2283/api");
        assert_eq!(api_base(&prof("http://imm.local/")), "http://imm.local/api");
    }

    #[test]
    fn agents_are_reused_and_isolated_by_config() {
        let secure = prof("https://imm.example.dev");
        let mut insecure = prof("https://imm.example.dev");
        insecure.insecure_tls = true;
        assert!(std::ptr::eq(http_agent(&secure), http_agent(&secure)));
        assert!(std::ptr::eq(transfer_agent(&secure), transfer_agent(&secure)));
        assert!(std::ptr::eq(http_agent(&insecure), http_agent(&insecure)));
        assert!(std::ptr::eq(transfer_agent(&insecure), transfer_agent(&insecure)));
        assert!(!std::ptr::eq(http_agent(&secure), http_agent(&insecure)));
        assert!(!std::ptr::eq(transfer_agent(&secure), transfer_agent(&insecure)));
        assert!(!std::ptr::eq(http_agent(&secure), transfer_agent(&secure)));
        assert!(!std::ptr::eq(http_agent(&insecure), transfer_agent(&insecure)));
    }

    #[test]
    fn api_agent_never_follows_redirects_with_the_api_key() {
        use std::io::{Read as _, Write as _};
        // First server answers with a cross-origin redirect; the second must
        // never receive the x-api-key header or even a connection.
        let leak = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        leak.set_nonblocking(true).unwrap();
        let leak_addr = leak.local_addr().unwrap();
        let redirector = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let redirector_addr = redirector.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = redirector.accept().unwrap();
            let mut head = [0u8; 1024];
            let n = sock.read(&mut head).unwrap();
            let head = String::from_utf8_lossy(&head[..n]);
            assert!(head.to_ascii_lowercase().contains("x-api-key: secret"), "{head}");
            let reply = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{leak_addr}/leak\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = sock.write_all(reply.as_bytes());
        });
        let p = prof(&format!("http://{redirector_addr}"));
        let agent = http_agent(&p);
        let url = format!("http://{redirector_addr}/api/assets/a1/original");
        let resp = agent.get(&url).header("x-api-key", "secret").call();
        // With max_redirects(0) the redirect is returned instead of followed.
        assert!(resp.is_ok(), "{:?}", resp.err());
        server.join().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(leak.accept().is_err(), "redirect target must not be contacted");
    }
}
