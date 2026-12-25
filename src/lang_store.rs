//! Online community language catalog (`kitsuneorg/folderfox-community`, `languages/`).
//!
//! All network calls run off the UI thread and are strictly user-initiated
//! (never triggered automatically at startup or when Settings opens).

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::i18n::{tr, trf};

pub const DEFAULT_CATALOG_URL: &str =
    "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/index.json";
pub const ALLOWED_LANG_URL_PREFIX: &str =
    "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/";
const MAX_INDEX_BYTES: u64 = 1 << 20; // 1 MiB
const MAX_LANG_BYTES: u64 = 4 << 20; // 4 MiB
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogLanguage {
    pub code: String,
    pub name: String,
    pub author: String,
    pub url: String,
    pub sha256: String,
    pub coverage: Option<u8>,
}

#[derive(Deserialize)]
struct RawIndex {
    #[serde(default)]
    languages: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawEntry {
    code: String,
    name: String,
    #[serde(default)]
    author: String,
    url: String,
    sha256: String,
    #[serde(default)]
    coverage: Option<u8>,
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
    std::env::var("FOLDERFOX_LANGUAGE_CATALOG_URL")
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

fn valid_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 32
        && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !matches!(code.to_ascii_lowercase().as_str(), "ru" | "en" | "template")
}

fn is_allowed_lang_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix(ALLOWED_LANG_URL_PREFIX) else {
        return false;
    };
    !rest.is_empty()
        && rest.len() > ".json".len()
        && rest.ends_with(".json")
        && !rest.contains('/')
        && !rest.contains('\\')
        && !rest.contains("..")
        && !rest.contains(['?', '#'])
        && !rest.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn item_url_allowed(url: &str, custom_catalog: Option<&str>) -> bool {
    let Some(custom) = custom_catalog else {
        return is_allowed_lang_url(url);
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
        || !rest.ends_with(".json")
        || rest.contains("..")
        || rest.contains('\\')
        || rest.contains('?')
        || rest.contains('#')
        || rest.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    rest.rsplit('/').next().is_some_and(|name| name.len() > ".json".len())
}

fn cache_path() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("lang-catalog-cache.json"))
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
pub fn parse_catalog(json: &str) -> Result<Vec<CatalogLanguage>, String> {
    let custom = custom_catalog_url();
    parse_catalog_with(json, custom.as_deref())
}

fn parse_catalog_with(json: &str, custom_catalog: Option<&str>) -> Result<Vec<CatalogLanguage>, String> {
    let raw: RawIndex =
        serde_json::from_str(json).map_err(|e| trf("некорректный JSON каталога: {}", &[&e]))?;
    let mut out = Vec::with_capacity(raw.languages.len());
    let mut seen_codes = std::collections::HashSet::new();
    for val in raw.languages {
        let Ok(e) = serde_json::from_value::<RawEntry>(val) else { continue };
        let code = e.code.trim();
        let name = e.name.trim();
        let url = e.url.trim();
        let url_ok = item_url_allowed(url, custom_catalog);
        if !valid_code(code)
            || !seen_codes.insert(code.to_ascii_lowercase())
            || name.is_empty()
            || name.chars().count() > 40
            || !valid_sha256(&e.sha256)
            || !url_ok
            || e.coverage.is_some_and(|c| c > 100)
        {
            continue;
        }
        let author = if e.author.trim().is_empty() {
            "community".to_string()
        } else {
            e.author.trim().chars().take(48).collect()
        };
        out.push(CatalogLanguage {
            code: code.to_string(),
            name: name.to_string(),
            author,
            url: url.to_string(),
            sha256: e.sha256.to_ascii_lowercase(),
            coverage: e.coverage,
        });
    }
    Ok(out)
}

/// Reads the last cached catalog from disk (if present).
pub fn load_cached() -> Option<Vec<CatalogLanguage>> {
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

/// Fetches the latest community language catalog and updates the local cache.
pub fn fetch_catalog() -> Result<Vec<CatalogLanguage>, String> {
    let url = catalog_url();
    let bytes = download_bytes(&url, MAX_INDEX_BYTES)?;
    let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    let langs = parse_catalog(&text)?;
    if let Some(path) = cache_path() {
        let _ = crate::util::write_bytes_atomic(&path, text.as_bytes(), false);
    }
    Ok(langs)
}

fn parse_verified_lang(bytes: &[u8], expected_sha: &str) -> Result<crate::i18n::UserLang, String> {
    let actual = sha256_hex(bytes);
    if actual != expected_sha.to_ascii_lowercase() {
        return Err(trf("не совпал SHA-256 (ожидалось {}, получено {})", &[&expected_sha, &actual]));
    }
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let lang =
        crate::i18n::parse_lang(text).map_err(|e| trf("некорректный файл языка: {}", &[&e]))?;
    if lang.strings.is_empty() {
        return Err(tr("в файле языка нет переводов").into());
    }
    Ok(lang)
}

const MANIFEST_FILE: &str = ".catalog-manifest.json";

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join(MANIFEST_FILE)
}

fn load_manifest(dir: &Path) -> BTreeMap<String, String> {
    std::fs::read(manifest_path(dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_manifest(dir: &Path, manifest: &BTreeMap<String, String>) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| trf("Не удалось сохранить: {}", &[&e]))?;
    crate::util::write_bytes_atomic(&manifest_path(dir), &bytes, false)
        .map_err(|e| trf("Не удалось сохранить: {}", &[&e]))
}

fn write_catalog_language(
    dir: &Path,
    code: &str,
    bytes: &[u8],
    sha256: &str,
) -> Result<(), String> {
    if !valid_code(code) {
        return Err(tr("недопустимый код языка").into());
    }
    std::fs::create_dir_all(dir).map_err(|e| trf("Не удалось сохранить: {}", &[&e]))?;
    let key = code.to_ascii_lowercase();
    let path = dir.join(format!("{code}.json"));
    let mut manifest = load_manifest(dir);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            if !meta.is_file() || meta.len() > MAX_LANG_BYTES {
                return Err(tr("локальный файл языка изменён пользователем и не перезаписан").into());
            }
            let existing =
                std::fs::read(&path).map_err(|e| trf("Не удалось сохранить: {}", &[&e]))?;
            let existing_sha = sha256_hex(&existing);
            let catalog_owned = manifest
                .get(&key)
                .is_some_and(|recorded| recorded.eq_ignore_ascii_case(&existing_sha));
            if !catalog_owned {
                return Err(tr("локальный файл языка изменён пользователем и не перезаписан").into());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(trf("Не удалось сохранить: {}", &[&e])),
    }
    crate::util::write_bytes_atomic(&path, bytes, false)
        .map_err(|e| trf("Не удалось сохранить: {}", &[&e]))?;
    manifest.insert(key, sha256.to_ascii_lowercase());
    save_manifest(dir, &manifest)
}

/// Downloads a catalog language, verifies SHA-256, parses it with `i18n::parse_lang`
/// and writes it atomically to `<config>/i18n/<code>.json`.
pub fn install_language(entry: &CatalogLanguage) -> Result<(String, String), String> {
    if !valid_code(&entry.code) {
        return Err(tr("недопустимый код языка").into());
    }
    let custom = custom_catalog_url();
    if !item_url_allowed(&entry.url, custom.as_deref()) {
        return Err(tr("ссылка языка вне официального каталога").into());
    }
    let bytes = download_bytes(&entry.url, MAX_LANG_BYTES)?;
    let lang = parse_verified_lang(&bytes, &entry.sha256)?;
    let dir = crate::i18n::dir().ok_or_else(|| tr("нет папки настроек").to_string())?;
    let actual_sha = sha256_hex(&bytes);
    write_catalog_language(&dir, &entry.code, &bytes, &actual_sha)?;
    Ok((entry.code.clone(), lang.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_language_catalog_and_skips_invalid_entries() {
        let sha = sha256_hex(b"lang");
        let raw = format!(
            r##"{{
              "version": 1,
              "languages": [
                {{
                  "code": "fr",
                  "name": "Français",
                  "author": "alice",
                  "url": "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/fr.json",
                  "sha256": "{sha}",
                  "coverage": 87
                }},
                {{
                  "code": "fr",
                  "name": "Duplicate",
                  "url": "https://example.com/fr.json",
                  "sha256": "{sha}"
                }},
                {{
                  "code": "ru",
                  "name": "Russian",
                  "url": "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/ru.json",
                  "sha256": "{sha}"
                }},
                {{
                  "code": "en",
                  "name": "English",
                  "url": "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/en.json",
                  "sha256": "{sha}"
                }},
                {{
                  "code": "template",
                  "name": "Template",
                  "url": "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/template.json",
                  "sha256": "{sha}"
                }},
                {{
                  "code": "bad/code",
                  "name": "Bad Code",
                  "url": "https://example.com/bad.json",
                  "sha256": "{sha}"
                }},
                {{
                  "code": "de",
                  "name": "Deutsch",
                  "url": "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/de.json",
                  "sha256": "{}",
                  "coverage": 101
                }},
                {{
                  "code": "es",
                  "name": "Español",
                  "url": "http://example.com/es.json",
                  "sha256": "{sha}"
                }},
                {{
                  "code": "zh",
                  "name": "中文",
                  "url": "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/zh.json",
                  "sha256": "{sha}"
                }}
              ]
            }}"##,
            sha.to_ascii_uppercase()
        );
        let list = parse_catalog(&raw).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].code, "fr");
        assert_eq!(list[0].name, "Français");
        assert_eq!(list[0].author, "alice");
        assert_eq!(list[0].coverage, Some(87));
        assert_eq!(list[0].sha256, sha);
        assert_eq!(list[1].code, "zh");
        assert_eq!(list[1].author, "community");
        assert_eq!(list[1].coverage, None);
    }

    #[test]
    fn rejects_reserved_and_malformed_codes() {
        for code in [
            "", "ru", "en", "template", "RU", "En", "Template", "rU", "tEmPlAtE", "a b", "a/b",
            "123456789012345678901234567890123",
        ] {
            assert!(!valid_code(code), "{code:?} should be rejected");
        }
        for code in ["de", "zh", "fr", "pt-BR", "zh_Hans", "x1"] {
            assert!(valid_code(code), "{code:?} should be accepted");
        }
    }

    #[test]
    fn rejects_reserved_codes_case_insensitively_and_dedupes_codes() {
        let sha = sha256_hex(b"lang");
        let raw = format!(
            r##"{{
              "languages": [
                {{"code":"FR","name":"Français","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/fr.json","sha256":"{sha}"}},
                {{"code":"fr","name":"Français 2","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/fr.json","sha256":"{sha}"}},
                {{"code":"RU","name":"Russian","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/ru.json","sha256":"{sha}"}},
                {{"code":"En","name":"English","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/en.json","sha256":"{sha}"}},
                {{"code":"Template","name":"Template","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/template.json","sha256":"{sha}"}}
              ]
            }}"##
        );
        let list = parse_catalog(&raw).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].code, "FR");
        assert_eq!(list[0].name, "Français");
    }

    #[test]
    fn parses_origins_and_rejects_spoofed_or_malformed_urls() {
        assert_eq!(
            parse_origin("https://Example.COM:443/languages/fr.json"),
            Some((
                Scheme::Https,
                "example.com".to_string(),
                Some(443),
                "/languages/fr.json"
            ))
        );
        assert_eq!(
            parse_origin("http://127.0.0.1:8080/fr.json").map(|(s, h, p, _)| (s, h, p)),
            Some((Scheme::Http, "127.0.0.1".to_string(), Some(8080)))
        );
        assert_eq!(
            parse_origin("http://[::1]:8080/fr.json").map(|(s, h, p, _)| (s, h, p)),
            Some((Scheme::Http, "[::1]".to_string(), Some(8080)))
        );
        for bad in [
            "http://127.0.0.1.evil.com/x.json",
            "http://127.0.0.1@evil.com/x.json",
            "http://127.0.0.1:99999/x.json",
            "http://127.0.0.1:0/x.json",
            "http://127.0.0.1:/x.json",
            "http://127.0.0.2/x.json",
            "http://localhost/x.json",
            "http://[::2]/x.json",
            "https://user@example.com/x.json",
            "https://example.com:abc/x.json",
            "ftp://example.com/x.json",
            "https:///x.json",
            "https://example.com/a b.json",
        ] {
            assert!(parse_origin(bad).is_none(), "{bad} should be rejected");
        }
    }

    #[test]
    fn custom_catalog_only_accepts_same_origin_language_urls() {
        let custom = Some("http://127.0.0.1:8080/index.json");
        assert!(item_url_allowed("http://127.0.0.1:8080/languages/fr.json", custom));
        assert!(item_url_allowed("http://127.0.0.1:8080/fr.json", custom));
        assert!(item_url_allowed("http://[::1]:8080/fr.json", Some("http://[::1]:8080/index.json")));
        for bad in [
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/fr.json",
            "http://127.0.0.1:9999/languages/fr.json",
            "http://127.0.0.1:8080.evil.com/fr.json",
            "http://127.0.0.1@evil.com/fr.json",
            "http://127.0.0.1:8080/../fr.json",
            "http://127.0.0.1:8080/fr.json?x=1",
            "http://127.0.0.1:8080/fr.json#x",
            "http://127.0.0.1:8080/fr.json\\x",
            "http://127.0.0.1:8080/fr.zip",
            "http://127.0.0.1:8080/.json",
        ] {
            assert!(!item_url_allowed(bad, custom), "{bad} should be rejected");
        }
        assert!(!item_url_allowed("http://127.0.0.1:8080/fr.json", None));
        assert!(item_url_allowed(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/fr.json",
            None
        ));
    }

    #[test]
    fn custom_catalog_parser_rejects_cross_origin_entries() {
        let sha = sha256_hex(b"lang");
        let raw = format!(
            r##"{{
              "languages": [
                {{"code":"ok","name":"OK","url":"http://127.0.0.1:8080/ok.json","sha256":"{sha}"}},
                {{"code":"cross","name":"Cross","url":"http://127.0.0.1:9090/cross.json","sha256":"{sha}"}},
                {{"code":"official","name":"Official","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/fr.json","sha256":"{sha}"}},
                {{"code":"spoof","name":"Spoof","url":"http://127.0.0.1.evil.com/x.json","sha256":"{sha}"}}
              ]
            }}"##
        );
        let list = parse_catalog_with(&raw, Some("http://127.0.0.1:8080/index.json")).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].code, "ok");
        let list = parse_catalog_with(&raw, None).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].code, "official");
    }

    #[test]
    fn validates_language_urls_strictly() {
        assert!(is_allowed_lang_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/fr.json"
        ));
        assert!(!is_allowed_lang_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/../secret.json"
        ));
        assert!(!is_allowed_lang_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/fr.zip"
        ));
        assert!(!is_allowed_lang_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/a/b.json"
        ));
        assert!(!is_allowed_lang_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/fr.json?x=1"
        ));
        assert!(!is_allowed_lang_url("https://evil.example/fr.json"));
    }

    #[test]
    fn verifies_sha_and_parses_language_with_parse_lang() {
        let body = r#"{"name":"Français","strings":{"Открыть":"Ouvrir"}}"#;
        let sha = sha256_hex(body.as_bytes());
        let lang = parse_verified_lang(body.as_bytes(), &sha).unwrap();
        assert_eq!(lang.name, "Français");
        assert_eq!(lang.strings.get("Открыть").map(String::as_str), Some("Ouvrir"));

        let bad_sha = parse_verified_lang(body.as_bytes(), &sha256_hex(b"other")).unwrap_err();
        assert!(bad_sha.contains("SHA-256"));

        let empty = r#"{"name":"Empty","strings":{}}"#;
        assert!(parse_verified_lang(empty.as_bytes(), &sha256_hex(empty.as_bytes())).is_err());
        assert!(parse_verified_lang(b"not json", &sha256_hex(b"not json")).is_err());
        assert!(parse_verified_lang(b"", &sha256_hex(b"")).is_err());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("folderfox-lang-store-{tag}-{}-{n}", std::process::id()))
    }

    #[test]
    fn catalog_install_writes_file_and_manifest_and_updates_unmodified_file() {
        let dir = temp_dir("install");
        let body1 = r#"{"name":"Français","strings":{"Открыть":"Ouvrir"}}"#.as_bytes();
        let sha1 = sha256_hex(body1);
        write_catalog_language(&dir, "fr", body1, &sha1).unwrap();
        assert_eq!(std::fs::read(dir.join("fr.json")).unwrap(), body1.to_vec());
        let manifest: BTreeMap<String, String> = serde_json::from_slice(
            &std::fs::read(dir.join(MANIFEST_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.get("fr").map(String::as_str), Some(sha1.as_str()));

        let body2 = r#"{"name":"Français 2","strings":{"Открыть":"Ouvrir 2"}}"#.as_bytes();
        let sha2 = sha256_hex(body2);
        write_catalog_language(&dir, "fr", body2, &sha2).unwrap();
        assert_eq!(std::fs::read(dir.join("fr.json")).unwrap(), body2.to_vec());
        let manifest: BTreeMap<String, String> = serde_json::from_slice(
            &std::fs::read(dir.join(MANIFEST_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.get("fr").map(String::as_str), Some(sha2.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_to_overwrite_user_created_or_edited_language_file() {
        let dir = temp_dir("protect");
        let user_body = r#"{"name":"Français","strings":{"Открыть":"Perso"}}"#.as_bytes();

        // User-created file with no catalog manifest entry.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fr.json"), user_body).unwrap();
        let attempt = r#"{"name":"Français","strings":{"Открыть":"Ouvrir"}}"#.as_bytes();
        let err = write_catalog_language(&dir, "fr", attempt, &sha256_hex(attempt)).unwrap_err();
        assert!(err.contains("изменён пользователем"), "{err}");
        assert_eq!(std::fs::read(dir.join("fr.json")).unwrap(), user_body.to_vec());
        assert!(!dir.join(MANIFEST_FILE).exists());

        // Catalog-installed file edited locally afterwards.
        std::fs::remove_file(dir.join("fr.json")).unwrap();
        let original = r#"{"name":"Français","strings":{"Открыть":"Ouvrir"}}"#.as_bytes();
        let sha_original = sha256_hex(original);
        write_catalog_language(&dir, "fr", original, &sha_original).unwrap();
        std::fs::write(dir.join("fr.json"), user_body).unwrap();
        let err = write_catalog_language(&dir, "fr", attempt, &sha256_hex(attempt)).unwrap_err();
        assert!(err.contains("изменён пользователем"), "{err}");
        assert_eq!(std::fs::read(dir.join("fr.json")).unwrap(), user_body.to_vec());
        let manifest: BTreeMap<String, String> = serde_json::from_slice(
            &std::fs::read(dir.join(MANIFEST_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.get("fr").map(String::as_str), Some(sha_original.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
