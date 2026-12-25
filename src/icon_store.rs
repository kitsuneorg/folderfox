//! Online community icon pack catalog (`kitsuneorg/folderfox-community`, `icons/`).
//!
//! All network calls run off the UI thread and are strictly user-initiated
//! (never triggered automatically at startup or when Settings opens).

use std::io::{Cursor, Read as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::i18n::{tr, trf};

pub const DEFAULT_CATALOG_URL: &str =
    "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/index.json";
pub const ALLOWED_PACK_URL_PREFIX: &str =
    "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/";
const MAX_INDEX_BYTES: u64 = 1 << 20; // 1 MiB
const MAX_PACK_BYTES: u64 = 16 << 20; // 16 MiB
const MAX_PACK_FILES: usize = 2048;
const MAX_EXTRACTED_BYTES: u64 = 32 << 20; // 32 MiB
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogIconPack {
    pub id: String,
    pub name: String,
    pub author: String,
    pub url: String,
    pub sha256: String,
    pub count: Option<u32>,
    #[allow(dead_code)]
    pub preview: Option<String>,
}

#[derive(Deserialize)]
struct RawIndex {
    #[serde(default)]
    packs: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawEntry {
    id: String,
    name: String,
    #[serde(default)]
    author: String,
    url: String,
    sha256: String,
    #[serde(default)]
    count: Option<u32>,
    #[serde(default)]
    preview: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scheme {
    Http,
    Https,
}

fn parse_port(s: &str) -> Option<u16> {
    if s.is_empty() || s.len() > 5 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u32 = s.parse().ok()?;
    (1..=65535).contains(&port).then_some(port as u16)
}

fn valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Parses `scheme://host[:port]<path>` structurally. HTTP is accepted only for
/// exact loopback hosts (`127.0.0.1` or `[::1]`); HTTPS requires a valid host.
fn parse_origin(url: &str) -> Option<(Scheme, String, Option<u16>, &str)> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (scheme, after) = if let Some(rest) = url.strip_prefix("https://") {
        (Scheme::Https, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (Scheme::Http, rest)
    } else {
        return None;
    };
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = &after[..end];
    let path_and_rest = &after[end..];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(bracket) = authority.strip_prefix('[') {
        let close = bracket.find(']')?;
        let inner = &bracket[..close];
        if inner.is_empty()
            || !inner.contains(':')
            || !inner.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return None;
        }
        let after_bracket = &bracket[close + 1..];
        let port = if after_bracket.is_empty() {
            None
        } else {
            let digits = after_bracket.strip_prefix(':')?;
            Some(parse_port(digits)?)
        };
        (format!("[{}]", inner.to_ascii_lowercase()), port)
    } else {
        if authority.contains('[') || authority.contains(']') {
            return None;
        }
        let (host, port) = match authority.split_once(':') {
            Some((host, digits)) => {
                if digits.contains(':') {
                    return None;
                }
                (host, Some(parse_port(digits)?))
            }
            None => (authority, None),
        };
        if !valid_hostname(host) {
            return None;
        }
        (host.to_ascii_lowercase(), port)
    };
    if scheme == Scheme::Http && host != "127.0.0.1" && host != "[::1]" {
        return None;
    }
    Some((scheme, host, port, path_and_rest))
}

fn custom_catalog_url() -> Option<String> {
    std::env::var("FOLDERFOX_ICON_CATALOG_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| parse_origin(s).is_some())
}

fn catalog_url() -> String {
    custom_catalog_url().unwrap_or_else(|| DEFAULT_CATALOG_URL.to_string())
}

fn valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_allowed_pack_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix(ALLOWED_PACK_URL_PREFIX) else {
        return false;
    };
    !rest.is_empty()
        && rest.len() > ".zip".len()
        && rest.ends_with(".zip")
        && !rest.contains('/')
        && !rest.contains('\\')
        && !rest.contains("..")
        && !rest.contains(['?', '#'])
        && !rest.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn item_url_allowed(url: &str, custom_catalog: Option<&str>) -> bool {
    let Some(custom) = custom_catalog else {
        return is_allowed_pack_url(url);
    };
    let Some((custom_scheme, custom_host, custom_port, _)) = parse_origin(custom) else {
        return false;
    };
    let Some((scheme, host, port, rest)) = parse_origin(url) else {
        return false;
    };
    if scheme != custom_scheme || host != custom_host || port != custom_port {
        return false;
    }
    if !rest.starts_with('/')
        || !rest.ends_with(".zip")
        || rest.contains("..")
        || rest.contains('\\')
        || rest.contains('?')
        || rest.contains('#')
        || rest.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    rest.rsplit('/').next().is_some_and(|name| name.len() > ".zip".len())
}

fn cache_path() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("icon-catalog-cache.json"))
}

fn agent() -> ureq::Agent {
    crate::util::ensure_tls_provider();
    ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .max_redirects(0)
        .build()
        .into()
}

/// Parses `index.json` into validated catalog entries, skipping malformed or duplicate items.
pub fn parse_catalog(json: &str) -> Result<Vec<CatalogIconPack>, String> {
    let custom = custom_catalog_url();
    parse_catalog_with(json, custom.as_deref())
}

fn parse_catalog_with(json: &str, custom_catalog: Option<&str>) -> Result<Vec<CatalogIconPack>, String> {
    let raw: RawIndex =
        serde_json::from_str(json).map_err(|e| trf("некорректный JSON каталога: {}", &[&e]))?;
    let mut out = Vec::with_capacity(raw.packs.len());
    let mut seen_ids = std::collections::HashSet::new();
    for val in raw.packs {
        let Ok(e) = serde_json::from_value::<RawEntry>(val) else { continue };
        let id = e.id.trim();
        let name = e.name.trim();
        let name_chars = name.chars().count();
        let url = e.url.trim();
        let url_ok = item_url_allowed(url, custom_catalog);
        if !valid_id(id)
            || !seen_ids.insert(id.to_string())
            || name.is_empty()
            || name_chars > 40
            || !valid_sha256(&e.sha256)
            || !url_ok
        {
            continue;
        }
        let author = if e.author.trim().is_empty() {
            "community".to_string()
        } else {
            e.author.trim().chars().take(48).collect()
        };
        out.push(CatalogIconPack {
            id: id.to_string(),
            name: name.to_string(),
            author,
            url: url.to_string(),
            sha256: e.sha256.to_ascii_lowercase(),
            count: e.count,
            preview: e.preview.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        });
    }
    Ok(out)
}

/// Reads the last cached catalog from disk (if present).
pub fn load_cached() -> Option<Vec<CatalogIconPack>> {
    let path = cache_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    parse_catalog(&text).ok()
}

fn download_bytes(url: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
    let mut resp = agent()
        .get(url)
        .header("User-Agent", &format!("FolderFox/{}", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(max_bytes + 1)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() as u64 > max_bytes {
        return Err(tr("ответ превышает допустимый размер").into());
    }
    Ok(out)
}

/// Fetches the latest community icon catalog and updates the local cache.
pub fn fetch_catalog() -> Result<Vec<CatalogIconPack>, String> {
    let url = catalog_url();
    let bytes = download_bytes(&url, MAX_INDEX_BYTES)?;
    let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    let packs = parse_catalog(&text)?;
    if let Some(path) = cache_path() {
        let _ = crate::util::write_bytes_atomic(&path, text.as_bytes(), false);
    }
    Ok(packs)
}

fn verify_sha256(bytes: &[u8], expected: &str) -> Result<(), String> {
    let actual = sha256_hex(bytes);
    if actual != expected.to_ascii_lowercase() {
        return Err(trf("не совпал SHA-256 (ожидалось {}, получено {})", &[&expected, &actual]));
    }
    Ok(())
}

fn icon_file_name(raw: &str) -> Result<String, String> {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.contains('\\')
        || raw.contains('\0')
        || raw.contains(':')
        || raw.contains("..")
    {
        return Err(trf("небезопасный путь в архиве: {}", &[&raw]));
    }
    let lower = raw.to_ascii_lowercase();
    let file_part = match lower.split_once('/') {
        None => lower.as_str(),
        Some(("icons", rest)) if !rest.contains('/') => rest,
        Some(_) => return Err(trf("недопустимый файл в архиве набора иконок: {}", &[&raw])),
    };
    if file_part.is_empty() {
        return Err(trf("недопустимый файл в архиве набора иконок: {}", &[&raw]));
    }
    let Some((stem, ext)) = file_part.rsplit_once('.') else {
        return Err(trf("недопустимый файл в архиве набора иконок: {}", &[&raw]));
    };
    if stem.is_empty()
        || !matches!(ext, "svg" | "png" | "ico" | "webp")
        || stem.chars().any(|c| c.is_control())
    {
        return Err(trf("недопустимый файл в архиве набора иконок: {}", &[&raw]));
    }
    Ok(file_part.to_string())
}

fn check_extract_budget(total: u64, add: u64) -> Result<u64, String> {
    let next = total.saturating_add(add);
    if next > MAX_EXTRACTED_BYTES {
        return Err(tr("в архиве слишком много данных").into());
    }
    Ok(next)
}

/// Reads icon files out of an in-memory ZIP archive, enforcing path, type and size safety.
fn extract_icon_files(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| trf("не удалось открыть архив набора иконок: {}", &[&e]))?;
    if archive.has_duplicate_names() {
        return Err(tr("архив содержит повторяющиеся имена файлов").into());
    }
    if archive.len() > MAX_PACK_FILES {
        return Err(tr("в архиве слишком много файлов").into());
    }
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| trf("не удалось открыть архив набора иконок: {}", &[&e]))?;
        if entry.is_symlink() {
            return Err(tr("архив содержит символическую ссылку").into());
        }
        let raw_name = entry
            .name()
            .map_err(|e| trf("небезопасный путь в архиве: {}", &[&e]))?
            .into_owned();
        // Reject unsafe paths even for entries we would otherwise ignore.
        if raw_name.is_empty()
            || raw_name.starts_with('/')
            || raw_name.contains('\\')
            || raw_name.contains('\0')
            || raw_name.contains(':')
            || raw_name.contains("..")
        {
            return Err(trf("небезопасный путь в архиве: {}", &[&raw_name]));
        }
        if entry.is_dir() || raw_name.ends_with('/') {
            continue;
        }
        let lower = raw_name.to_ascii_lowercase();
        if lower == "__macosx" || lower.starts_with("__macosx/") {
            continue;
        }
        let filename = icon_file_name(&raw_name)?;
        if !seen.insert(filename.clone()) {
            return Err(trf("файл повторяется в архиве: {}", &[&filename]));
        }
        let declared = entry.size();
        check_extract_budget(total, declared)?;
        let remaining = MAX_EXTRACTED_BYTES - total;
        let mut data = Vec::with_capacity((declared as usize).min(1 << 20));
        let mut reader = entry.take(remaining + 1);
        reader
            .read_to_end(&mut data)
            .map_err(|e| trf("не удалось прочитать файл архива: {}", &[&e]))?;
        if data.len() as u64 > remaining {
            return Err(tr("в архиве слишком много данных").into());
        }
        total = check_extract_budget(total, data.len() as u64)?;
        out.push((filename, data));
    }
    if out.is_empty() {
        return Err(tr("в наборе иконок нет файлов иконок").into());
    }
    Ok(out)
}

struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn write_pack_files(dir: &Path, files: &[(String, Vec<u8>)]) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| trf("не удалось создать папку набора иконок: {}", &[&e]))?;
    for (name, data) in files {
        if name.is_empty()
            || name.contains('/')
            || name.contains('\\')
            || name.contains("..")
            || name.contains('\0')
            || name.contains(':')
        {
            return Err(trf("недопустимый файл в архиве набора иконок: {}", &[&name]));
        }
        std::fs::write(dir.join(name), data)
            .map_err(|e| trf("не удалось записать файл набора иконок: {}", &[&e]))?;
    }
    Ok(())
}

const MAX_CATALOG_MARKER_BYTES: u64 = 4 << 10;

#[derive(Deserialize)]
struct CatalogMarker {
    id: String,
    sha256: String,
}

/// True only for a real directory containing our regular ownership marker
/// for `expected_id` with a syntactically valid SHA-256. Symlinks are refused.
fn is_owned_catalog_dir(dir: &Path, expected_id: &str) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(dir) else { return false };
    if !meta.is_dir() {
        return false;
    }
    let marker_path = dir.join(".folderfox-catalog.json");
    let Ok(marker_meta) = std::fs::symlink_metadata(&marker_path) else { return false };
    if !marker_meta.is_file() || marker_meta.len() > MAX_CATALOG_MARKER_BYTES {
        return false;
    }
    let Ok(file) = std::fs::File::open(&marker_path) else { return false };
    let mut bytes = Vec::with_capacity(marker_meta.len() as usize);
    if file.take(MAX_CATALOG_MARKER_BYTES + 1).read_to_end(&mut bytes).is_err()
        || bytes.len() as u64 > MAX_CATALOG_MARKER_BYTES
    {
        return false;
    }
    let Ok(marker) = serde_json::from_slice::<CatalogMarker>(&bytes) else { return false };
    marker.id == expected_id && valid_sha256(&marker.sha256)
}

fn stale_backups(base: &Path, id: &str) -> Vec<PathBuf> {
    let prefix = format!(".old-catalog-{id}-");
    let Ok(rd) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let suffix = name.strip_prefix(&prefix)?;
            if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
                let path = e.path();
                is_owned_catalog_dir(&path, id).then_some(path)
            } else {
                None
            }
        })
        .collect();
    out.sort();
    out
}

fn swap_pack_dir(
    base: &Path,
    id: &str,
    sha256: &str,
    files: &[(String, Vec<u8>)],
) -> Result<String, String> {
    if !valid_id(id) {
        return Err(tr("недопустимый идентификатор набора иконок").into());
    }
    std::fs::create_dir_all(base)
        .map_err(|e| trf("не удалось создать папку набора иконок: {}", &[&e]))?;
    let pack_name = format!("catalog-{id}");
    let target = base.join(&pack_name);
    let mut leftovers = stale_backups(base, id);

    // A crash between the two renames leaves `target` missing with an
    // `.old-catalog-<id>-*` backup behind. Restore it first so the ownership
    // check sees the previous catalog pack (or refuses legacy/user data).
    if std::fs::symlink_metadata(&target).is_err() {
        for i in 0..leftovers.len() {
            if std::fs::rename(&leftovers[i], &target).is_ok() {
                leftovers.remove(i);
                break;
            }
        }
    }

    let had_target = std::fs::symlink_metadata(&target).is_ok();
    if had_target && !is_owned_catalog_dir(&target, id) {
        return Err(tr("папка набора иконок уже существует и не создана каталогом").into());
    }

    let pid = std::process::id();
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = loop {
        let n = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = base.join(format!(".tmp-catalog-{id}-{pid}-{n}"));
        match std::fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(trf("не удалось создать папку набора иконок: {}", &[&e])),
        }
    };
    let mut cleanup = Cleanup(temp.clone());
    write_pack_files(&temp.join("icons"), files)?;
    let marker = serde_json::json!({
        "id": id,
        "sha256": sha256.to_ascii_lowercase(),
    });
    let marker_bytes = serde_json::to_vec(&marker)
        .map_err(|e| trf("не удалось установить набор иконок: {}", &[&e]))?;
    std::fs::write(temp.join(".folderfox-catalog.json"), marker_bytes)
        .map_err(|e| trf("не удалось установить набор иконок: {}", &[&e]))?;

    let mut backup = base.join(format!(".old-catalog-{id}-{pid}"));
    let mut suffix = 0u32;
    while std::fs::symlink_metadata(&backup).is_ok() {
        suffix += 1;
        backup = base.join(format!(".old-catalog-{id}-{pid}{suffix}"));
    }
    if had_target {
        std::fs::rename(&target, &backup)
            .map_err(|e| trf("не удалось установить набор иконок: {}", &[&e]))?;
    }
    match std::fs::rename(&temp, &target) {
        Ok(()) => {
            cleanup.0 = PathBuf::new();
            if had_target {
                let _ = std::fs::remove_dir_all(&backup);
            }
            for stale in leftovers {
                let _ = std::fs::remove_dir_all(&stale);
            }
            Ok(pack_name)
        }
        Err(e) => {
            if had_target {
                let _ = std::fs::rename(&backup, &target);
            }
            Err(trf("не удалось установить набор иконок: {}", &[&e]))
        }
    }
}

/// Downloads a catalog icon pack, verifies SHA-256, extracts only safe flat icon
/// files and swaps it into `<config>/themes/catalog-<id>/icons/`.
pub fn install_pack(entry: &CatalogIconPack) -> Result<String, String> {
    if !valid_id(&entry.id) {
        return Err(tr("недопустимый идентификатор набора иконок").into());
    }
    let custom = custom_catalog_url();
    if !item_url_allowed(&entry.url, custom.as_deref()) {
        return Err(tr("ссылка набора иконок вне официального каталога").into());
    }
    let bytes = download_bytes(&entry.url, MAX_PACK_BYTES)?;
    verify_sha256(&bytes, &entry.sha256)?;
    let files = extract_icon_files(&bytes)?;
    let base = crate::icon_theme::icons_dir().ok_or_else(|| tr("нет папки настроек").to_string())?;
    let pack_name = swap_pack_dir(&base, &entry.id, &entry.sha256, &files)?;
    crate::icon_theme::rescan();
    Ok(pack_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("folderfox-icon-store-{tag}-{}-{n}", std::process::id()))
    }

    #[test]
    fn parses_catalog_and_skips_malformed_or_duplicate_entries() {
        let sha = sha256_hex(b"pack");
        let raw = format!(
            r##"{{
              "version": 1,
              "extra": true,
              "packs": [
                {{
                  "id": "my-pack",
                  "name": "My Pack",
                  "author": "alice",
                  "url": "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/my-pack.zip",
                  "sha256": "{sha}",
                  "count": 12,
                  "preview": " "
                }},
                {{
                  "id": "my-pack",
                  "name": "Duplicate",
                  "url": "https://example.com/dup.zip",
                  "sha256": "{sha}"
                }},
                {{
                  "id": "bad.id",
                  "name": "Bad Id",
                  "url": "https://example.com/bad.zip",
                  "sha256": "{sha}"
                }},
                {{
                  "id": "bad-name",
                  "name": "   ",
                  "url": "https://example.com/bad.zip",
                  "sha256": "{sha}"
                }},
                {{
                  "id": "bad-sha",
                  "name": "Bad Sha",
                  "url": "https://example.com/bad.zip",
                  "sha256": "abc"
                }},
                {{
                  "id": "bad-url",
                  "name": "Bad Url",
                  "url": "http://example.com/bad.zip",
                  "sha256": "{sha}"
                }},
                {{
                  "id": "community",
                  "name": "Community Pack",
                  "url": "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/community.zip",
                  "sha256": "{}"
                }}
              ]
            }}"##,
            sha.to_ascii_uppercase()
        );
        let list = parse_catalog(&raw).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "my-pack");
        assert_eq!(list[0].author, "alice");
        assert_eq!(list[0].count, Some(12));
        assert_eq!(list[0].preview, None);
        assert_eq!(list[0].sha256, sha);
        assert_eq!(list[1].id, "community");
        assert_eq!(list[1].author, "community");
        assert_eq!(list[1].count, None);
    }

    #[test]
    fn parses_origins_and_rejects_spoofed_or_malformed_urls() {
        assert_eq!(
            parse_origin("https://Example.COM:443/packs/a.zip"),
            Some((Scheme::Https, "example.com".to_string(), Some(443), "/packs/a.zip"))
        );
        assert_eq!(
            parse_origin("http://127.0.0.1:8080/a.zip").map(|(s, h, p, _)| (s, h, p)),
            Some((Scheme::Http, "127.0.0.1".to_string(), Some(8080)))
        );
        assert_eq!(
            parse_origin("http://[::1]:8080/a.zip").map(|(s, h, p, _)| (s, h, p)),
            Some((Scheme::Http, "[::1]".to_string(), Some(8080)))
        );
        for bad in [
            "http://127.0.0.1.evil.com/x.zip",
            "http://127.0.0.1@evil.com/x.zip",
            "http://127.0.0.1:99999/x.zip",
            "http://127.0.0.1:0/x.zip",
            "http://127.0.0.1:/x.zip",
            "http://127.0.0.2/x.zip",
            "http://localhost/x.zip",
            "http://[::2]/x.zip",
            "https://user@example.com/x.zip",
            "https://example.com:abc/x.zip",
            "ftp://example.com/x.zip",
            "https:///x.zip",
            "https://example.com/a b.zip",
        ] {
            assert!(parse_origin(bad).is_none(), "{bad} should be rejected");
        }
    }

    #[test]
    fn custom_catalog_only_accepts_same_origin_pack_urls() {
        let custom = Some("http://127.0.0.1:8080/index.json");
        assert!(item_url_allowed("http://127.0.0.1:8080/packs/a.zip", custom));
        assert!(item_url_allowed("http://127.0.0.1:8080/nested/a.zip", custom));
        assert!(item_url_allowed("http://[::1]:8080/a.zip", Some("http://[::1]:8080/index.json")));
        for bad in [
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/a.zip",
            "http://127.0.0.1:9999/packs/a.zip",
            "http://127.0.0.1:8080.evil.com/a.zip",
            "http://127.0.0.1@evil.com/a.zip",
            "http://127.0.0.1:8080/../a.zip",
            "http://127.0.0.1:8080/a.zip?x=1",
            "http://127.0.0.1:8080/a.zip#x",
            "http://127.0.0.1:8080/a.zip\\x",
            "http://127.0.0.1:8080/a.json",
            "http://127.0.0.1:8080/.zip",
        ] {
            assert!(!item_url_allowed(bad, custom), "{bad} should be rejected");
        }
        assert!(!item_url_allowed("http://127.0.0.1:8080/packs/a.zip", None));
        assert!(item_url_allowed(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/a.zip",
            None
        ));
    }

    #[test]
    fn custom_catalog_parser_rejects_cross_origin_entries() {
        let sha = sha256_hex(b"pack");
        let raw = format!(
            r#"{{
              "packs": [
                {{"id":"ok","name":"OK","url":"http://127.0.0.1:8080/packs/ok.zip","sha256":"{sha}"}},
                {{"id":"cross","name":"Cross","url":"http://127.0.0.1:9090/packs/cross.zip","sha256":"{sha}"}},
                {{"id":"official","name":"Official","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/o.zip","sha256":"{sha}"}},
                {{"id":"spoof","name":"Spoof","url":"http://127.0.0.1.evil.com/x.zip","sha256":"{sha}"}}
              ]
            }}"#
        );
        let list = parse_catalog_with(&raw, Some("http://127.0.0.1:8080/index.json")).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "ok");
        let list = parse_catalog_with(&raw, None).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "official");
    }

    #[test]
    fn validates_pack_urls_strictly() {
        assert!(is_allowed_pack_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/my-pack.zip"
        ));
        assert!(!is_allowed_pack_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/../secret.zip"
        ));
        assert!(!is_allowed_pack_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/sub/my-pack.zip"
        ));
        assert!(!is_allowed_pack_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/my-pack.json"
        ));
        assert!(!is_allowed_pack_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/my-pack.zip?x=1"
        ));
        assert!(!is_allowed_pack_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/my-pack.zip#x"
        ));
        assert!(!is_allowed_pack_url("https://evil.example/my-pack.zip"));
    }

    #[test]
    fn sha256_mismatch_is_rejected_before_opening_archive() {
        let bytes = b"not a zip at all";
        let good = sha256_hex(bytes);
        assert!(verify_sha256(bytes, &good).is_ok());
        assert!(verify_sha256(bytes, &good.to_ascii_uppercase()).is_ok());
        let err = verify_sha256(bytes, &sha256_hex(b"other")).unwrap_err();
        assert!(err.contains("SHA-256"));
    }

    #[test]
    fn extracts_safe_flat_icons_and_normalizes_names() {
        let bytes = zip_bytes(&[
            ("Folder.SVG", &b"<svg/>"[..]),
            ("icons/PDF.PNG", &b"png"[..]),
            ("icons/icon.ico", &b"ico"[..]),
            ("icons/pic.webp", &b"webp"[..]),
            ("__MACOSX/._Folder.SVG", &b"junk"[..]),
        ]);
        let files = extract_icon_files(&bytes).unwrap();
        let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["folder.svg", "pdf.png", "icon.ico", "pic.webp"]);
        assert_eq!(files[0].1.as_slice(), &b"<svg/>"[..]);
    }

    #[test]
    fn rejects_unsafe_paths_extensions_and_empty_packs() {
        for (name, payload) in [
            ("../evil.svg", &b"x"[..]),
            ("/etc/evil.svg", &b"x"[..]),
            ("icons/../evil.svg", &b"x"[..]),
            ("icons/sub/evil.svg", &b"x"[..]),
            ("other/evil.svg", &b"x"[..]),
            ("evil.txt", &b"x"[..]),
            (".svg", &b"x"[..]),
            ("sub\\evil.svg", &b"x"[..]),
            ("C:evil.svg", &b"x"[..]),
        ] {
            let bytes = zip_bytes(&[(name, payload)]);
            assert!(extract_icon_files(&bytes).is_err(), "{name} should be rejected");
        }

        let dup = zip_bytes(&[("Folder.svg", &b"a"[..]), ("icons/folder.SVG", &b"b"[..])]);
        assert!(extract_icon_files(&dup).is_err());

        let empty = zip_bytes(&[("__MACOSX/._x.svg", &b"a"[..])]);
        assert!(extract_icon_files(&empty).is_err());
    }

    #[test]
    fn rejects_symlinks() {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        w.add_symlink("evil.svg", "/etc/passwd", opts).unwrap();
        let bytes = w.finish().unwrap().into_inner();
        assert!(extract_icon_files(&bytes).is_err());
    }

    #[test]
    fn rejects_too_many_files_and_oversized_payloads() {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        for i in 0..=MAX_PACK_FILES {
            w.start_file(format!("f{i}.svg"), opts).unwrap();
        }
        let bytes = w.finish().unwrap().into_inner();
        assert!(extract_icon_files(&bytes).is_err());

        assert!(check_extract_budget(MAX_EXTRACTED_BYTES, 1).is_err());
        assert_eq!(check_extract_budget(0, 1).unwrap(), 1);
    }

    #[test]
    fn rejects_duplicate_raw_zip_entry_names() {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        w.start_file("folder.svg", opts).unwrap();
        w.write_all(b"<svg/>").unwrap();
        w.start_file("Folder.svg", opts).unwrap();
        w.write_all(b"<svg/>").unwrap();
        let mut bytes = w.finish().unwrap().into_inner();
        let needle = b"Folder.svg";
        let hits: Vec<usize> = bytes
            .windows(needle.len())
            .enumerate()
            .filter(|(_, window)| *window == needle)
            .map(|(i, _)| i)
            .collect();
        assert!(hits.len() >= 2, "expected local and central directory names");
        for i in hits {
            bytes[i..i + needle.len()].copy_from_slice(b"folder.svg");
        }
        let archive = zip::ZipArchive::new(Cursor::new(bytes.as_slice())).unwrap();
        assert!(archive.has_duplicate_names());
        assert!(extract_icon_files(&bytes).is_err());
    }

    #[test]
    fn swaps_catalog_pack_without_touching_user_packs() {
        let base = temp_dir("swap");
        let user = base.join("my-user-pack").join("icons");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join("folder.svg"), b"user").unwrap();

        let files = vec![("folder.svg".to_string(), b"pack".to_vec())];
        let sha1 = sha256_hex(b"pack-1");
        let name = swap_pack_dir(&base, "demo", &sha1, &files).unwrap();
        assert_eq!(name, "catalog-demo");
        assert_eq!(
            std::fs::read(base.join("catalog-demo").join("icons").join("folder.svg")).unwrap(),
            b"pack".to_vec()
        );
        assert_eq!(std::fs::read(user.join("folder.svg")).unwrap(), b"user".to_vec());
        let marker: serde_json::Value = serde_json::from_slice(
            &std::fs::read(base.join("catalog-demo").join(".folderfox-catalog.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(marker.get("id").and_then(|v| v.as_str()), Some("demo"));
        assert_eq!(marker.get("sha256").and_then(|v| v.as_str()), Some(sha1.as_str()));

        let files2 = vec![("file.svg".to_string(), b"new".to_vec())];
        let sha2 = sha256_hex(b"pack-2");
        swap_pack_dir(&base, "demo", &sha2, &files2).unwrap();
        assert!(!base.join("catalog-demo").join("icons").join("folder.svg").exists());
        assert_eq!(
            std::fs::read(base.join("catalog-demo").join("icons").join("file.svg")).unwrap(),
            b"new".to_vec()
        );
        let marker: serde_json::Value = serde_json::from_slice(
            &std::fs::read(base.join("catalog-demo").join(".folderfox-catalog.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(marker.get("sha256").and_then(|v| v.as_str()), Some(sha2.as_str()));
        assert!(swap_pack_dir(&base, "../bad", &sha2, &files).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn refuses_to_overwrite_user_catalog_folder_without_marker() {
        let base = temp_dir("user-catalog");
        let user_icons = base.join("catalog-foo").join("icons");
        std::fs::create_dir_all(&user_icons).unwrap();
        std::fs::write(user_icons.join("folder.svg"), b"user").unwrap();
        let files = vec![("folder.svg".to_string(), b"pack".to_vec())];
        let err = swap_pack_dir(&base, "foo", &sha256_hex(b"zip"), &files).unwrap_err();
        assert!(err.contains("не создана каталогом"), "{err}");
        assert_eq!(std::fs::read(user_icons.join("folder.svg")).unwrap(), b"user");
        assert!(!base.join("catalog-foo").join(".folderfox-catalog.json").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn recovers_interrupted_swap_backup_before_installing() {
        let base = temp_dir("recover");
        let old_sha = sha256_hex(b"old");
        let old_files = vec![("folder.svg".to_string(), b"old".to_vec())];
        swap_pack_dir(&base, "foo", &old_sha, &old_files).unwrap();
        let target = base.join("catalog-foo");
        let backup = base.join(".old-catalog-foo-999999");
        std::fs::rename(&target, &backup).unwrap();
        assert!(!target.exists());
        let new_sha = sha256_hex(b"new");
        let new_files = vec![("folder.svg".to_string(), b"new".to_vec())];
        swap_pack_dir(&base, "foo", &new_sha, &new_files).unwrap();
        assert_eq!(std::fs::read(target.join("icons").join("folder.svg")).unwrap(), b"new");
        assert!(!backup.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn refuses_catalog_dir_with_invalid_ownership_marker() {
        let valid_sha = sha256_hex(b"pack");
        let files = vec![("folder.svg".to_string(), b"pack".to_vec())];
        let cases = [
            String::new(),
            "{}".to_string(),
            format!(r#"{{"id":"other","sha256":"{valid_sha}"}}"#),
            r#"{"id":"foo","sha256":"nothex"}"#.to_string(),
        ];
        for (i, marker) in cases.iter().enumerate() {
            let base = temp_dir(&format!("bad-marker-{i}"));
            let target = base.join("catalog-foo");
            let user_icons = target.join("icons");
            std::fs::create_dir_all(&user_icons).unwrap();
            std::fs::write(user_icons.join("folder.svg"), b"user").unwrap();
            std::fs::write(target.join(".folderfox-catalog.json"), marker).unwrap();
            let err = swap_pack_dir(&base, "foo", &valid_sha, &files).unwrap_err();
            assert!(err.contains("не создана каталогом"), "case {i}: {err}");
            assert_eq!(std::fs::read(user_icons.join("folder.svg")).unwrap(), b"user".to_vec());
            assert_eq!(
                std::fs::read(target.join(".folderfox-catalog.json")).unwrap(),
                marker.as_bytes().to_vec(),
                "case {i}: marker must stay untouched"
            );
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    #[test]
    fn never_deletes_or_recovers_unowned_old_catalog_dirs() {
        let files = vec![("folder.svg".to_string(), b"pack".to_vec())];
        let sha = sha256_hex(b"pack");

        // A missing target must not make swap adopt an unowned dangling backup.
        let base = temp_dir("unowned-backup-missing");
        let unowned = base.join(".old-catalog-foo-999");
        std::fs::create_dir_all(unowned.join("icons")).unwrap();
        std::fs::write(unowned.join("icons/folder.svg"), b"user").unwrap();
        swap_pack_dir(&base, "foo", &sha, &files).unwrap();
        assert_eq!(std::fs::read(base.join("catalog-foo/icons/folder.svg")).unwrap(), b"pack".to_vec());
        assert_eq!(std::fs::read(unowned.join("icons/folder.svg")).unwrap(), b"user".to_vec());
        let _ = std::fs::remove_dir_all(&base);

        // Replacing an owned pack must not clean up an unowned look-alike backup.
        let base = temp_dir("unowned-backup-existing");
        swap_pack_dir(&base, "foo", &sha, &files).unwrap();
        let unowned = base.join(".old-catalog-foo-999");
        std::fs::create_dir_all(&unowned).unwrap();
        std::fs::write(unowned.join("keep.txt"), b"keep").unwrap();
        let files2 = vec![("folder.svg".to_string(), b"new".to_vec())];
        swap_pack_dir(&base, "foo", &sha256_hex(b"new"), &files2).unwrap();
        assert_eq!(std::fs::read(base.join("catalog-foo/icons/folder.svg")).unwrap(), b"new".to_vec());
        assert_eq!(std::fs::read(unowned.join("keep.txt")).unwrap(), b"keep".to_vec());
        let _ = std::fs::remove_dir_all(&base);
    }
}
