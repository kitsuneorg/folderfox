//! Online community theme catalog (`kitsuneorg/folderfox-community`) and 1-click
//! theme publisher (via Cloudflare Worker -> GitHub Pull Request for review).
//!
//! All network calls run off the UI thread and are strictly user-initiated
//! (never triggered automatically at startup).

use std::io::Read as _;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

use crate::catalog_http::{
    agent, custom_catalog_file_url_allowed, download_bytes, is_allowed_custom_url, same_origin, sha256_hex,
    valid_sha256,
};
use crate::i18n::{tr, trf};
use crate::themes::UserTheme;

pub const DEFAULT_CATALOG_URL: &str =
    "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/index.json";
pub const DEFAULT_SUBMIT_URL: &str =
    "https://folderfox-theme-submit.kitsuneorg.workers.dev/submit";
const ALLOWED_THEME_URL_PREFIX: &str =
    "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/";
const ALLOWED_PR_URL_PREFIX: &str =
    "https://github.com/kitsuneorg/folderfox-community/pull/";
const MAX_INDEX_BYTES: u64 = 1 << 20; // 1 MiB
const MAX_THEME_BYTES: u64 = 16 * 1024; // 16 KiB
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogTheme {
    pub id: String,
    pub name: String,
    pub author: String,
    pub dark: bool,
    pub colors: [u32; 6],
    pub accent: u32,
    pub url: String,
    pub sha256: String,
    /// Optional Theme Schema v2 design metadata (`design_version` from `index.json`).
    pub design_version: Option<u32>,
    /// Optional ISO-8601 publish timestamp from `index.json` (at most 32 chars).
    pub published_at: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SubmitRequest {
    pub name: String,
    pub author: String,
    pub dark: bool,
    pub colors: [u32; 6],
    pub accent: u32,
    pub design: Option<crate::design::style::DesignSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmitResult {
    pub pr_url: String,
    pub pr_number: Option<u64>,
}

#[derive(Deserialize)]
struct RawIndex {
    #[serde(default)]
    themes: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawEntry {
    id: String,
    name: String,
    #[serde(default)]
    author: String,
    dark: bool,
    colors: Vec<String>,
    accent: String,
    url: String,
    sha256: String,
    #[serde(default)]
    published_at: Option<String>,
}

fn custom_catalog_url() -> Option<String> {
    std::env::var("FOLDERFOX_THEME_CATALOG_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| is_allowed_custom_url(s))
}

/// Likes and sort metadata belong to the official catalog only; custom test
/// catalog URLs never talk to the likes backend.
pub fn is_official_catalog() -> bool {
    custom_catalog_url().is_none()
}

fn catalog_url() -> String {
    custom_catalog_url().unwrap_or_else(|| DEFAULT_CATALOG_URL.to_string())
}

fn parse_published_at(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty()
        || s.chars().count() > 32
        || s.chars().any(|c| c.is_control())
    {
        return None;
    }
    Some(s.to_string())
}

fn resolve_submit_url(env_val: Option<&str>) -> Result<String, String> {
    match env_val.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(DEFAULT_SUBMIT_URL.to_string()),
        Some(url) if is_allowed_custom_url(url) => Ok(url.to_string()),
        Some(_) => Err(tr("Недопустимый URL сервера отправки тем").to_string()),
    }
}

pub fn submit_url() -> Result<String, String> {
    let val = std::env::var("FOLDERFOX_THEME_SUBMIT_URL").ok();
    resolve_submit_url(val.as_deref())
}

fn is_allowed_theme_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix(ALLOWED_THEME_URL_PREFIX) else {
        return false;
    };
    !rest.is_empty()
        && rest.ends_with(".json")
        && !rest.contains('/')
        && !rest.contains('\\')
        && !rest.contains("..")
        && !rest.contains(['?', '#'])
}

fn item_url_allowed(url: &str, custom_catalog: Option<&str>) -> bool {
    let Some(custom) = custom_catalog else {
        return is_allowed_theme_url(url);
    };
    same_origin(url, custom) && custom_catalog_file_url_allowed(url, custom, ".json")
}

pub fn is_safe_pr_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix(ALLOWED_PR_URL_PREFIX) else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

fn cache_path() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("theme-catalog-cache.json"))
}

fn parse_hex_rgb(s: &str) -> Option<u32> {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

/// Parses `index.json` into validated catalog entries, skipping malformed or duplicate items.
pub fn parse_catalog(json: &str) -> Result<Vec<CatalogTheme>, String> {
    let custom = custom_catalog_url();
    parse_catalog_with(json, custom.as_deref())
}

fn parse_catalog_with(json: &str, custom_catalog: Option<&str>) -> Result<Vec<CatalogTheme>, String> {
    let raw: RawIndex =
        serde_json::from_str(json).map_err(|e| trf("некорректный JSON каталога: {}", &[&e]))?;
    let mut out = Vec::with_capacity(raw.themes.len());
    let mut seen_ids = std::collections::HashSet::new();
    for val in raw.themes {
        let design_version = val
            .get("design_version")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok());
        let Ok(e) = serde_json::from_value::<RawEntry>(val) else { continue };
        let id = e.id.trim();
        let name = e.name.trim();
        let name_chars = name.chars().count();
        let url = e.url.trim();
        if id.is_empty()
            || name.is_empty()
            || name_chars > 40
            || e.colors.len() != 6
        {
            continue;
        }
        let mut colors = [0u32; 6];
        let mut ok = true;
        for (i, hex) in e.colors.iter().enumerate() {
            match parse_hex_rgb(hex) {
                Some(rgb) => colors[i] = rgb,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        let Some(accent) = parse_hex_rgb(&e.accent) else { continue };
        if !ok || !valid_sha256(&e.sha256) || !item_url_allowed(url, custom_catalog)
            || !seen_ids.insert(id.to_string())
        {
            continue;
        }
        let author = if e.author.trim().is_empty() {
            "community".to_string()
        } else {
            e.author.trim().chars().take(48).collect()
        };
        out.push(CatalogTheme {
            id: id.to_string(),
            name: name.to_string(),
            author,
            dark: e.dark,
            colors,
            accent,
            url: url.to_string(),
            sha256: e.sha256.to_ascii_lowercase(),
            design_version,
            published_at: parse_published_at(e.published_at.as_deref()),
        });
    }
    Ok(out)
}

/// Reads the last cached catalog from disk (if present).
pub fn load_cached() -> Option<Vec<CatalogTheme>> {
    let path = cache_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    parse_catalog(&text).ok()
}

/// Fetches the latest community theme catalog from GitHub and updates the local cache.
pub fn fetch_catalog() -> Result<Vec<CatalogTheme>, String> {
    let url = catalog_url();
    let bytes = download_bytes(&url, MAX_INDEX_BYTES, TIMEOUT)?;
    let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    let themes = parse_catalog(&text)?;
    if let Some(path) = cache_path() {
        let _ = crate::util::write_bytes_atomic(&path, text.as_bytes(), false);
    }
    Ok(themes)
}

/// Downloads a catalog theme, verifies its SHA-256 digest and palette metadata,
/// and installs it into `catalog-<id>.json` without overwriting local user themes.
pub fn install_theme(entry: &CatalogTheme) -> Result<UserTheme, String> {
    let custom = custom_catalog_url();
    if !item_url_allowed(&entry.url, custom.as_deref()) {
        return Err(tr("ссылка темы вне официального каталога").into());
    }
    let bytes = download_bytes(&entry.url, MAX_THEME_BYTES, TIMEOUT)?;
    let actual = sha256_hex(&bytes);
    if actual != entry.sha256.to_ascii_lowercase() {
        return Err(trf("не совпал SHA-256 (ожидалось {}, получено {})", &[&entry.sha256, &actual]));
    }
    let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    crate::themes::install_catalog_json(&text, &entry.id, entry.dark, entry.colors, entry.accent)
}

pub fn build_submit_payload(req: &SubmitRequest) -> Result<serde_json::Value, String> {
    let name = req.name.trim();
    let chars = name.chars().count();
    if chars == 0 || chars > 40 || name.chars().any(|c| c.is_control()) {
        return Err(tr("название темы должно быть от 1 до 40 символов").into());
    }
    let author: String = req
        .author
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(48)
        .collect();
    let design = req.design.clone().filter(|d| !d.is_empty());
    if let Some(design) = &design {
        design.validate()?;
    }
    let theme = UserTheme {
        name: name.to_string(),
        dark: req.dark,
        colors: req.colors,
        accent: Some(req.accent),
        states: None,
        design,
        ui_font: None,
        mono_font: None,
    };
    Ok(crate::themes::theme_to_json_value(
        &theme,
        Some(if author.is_empty() { "anonymous" } else { author.as_str() }),
    ))
}

#[derive(Deserialize)]
struct SubmitResponse {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    pr_url: String,
    #[serde(default)]
    pr_number: Option<u64>,
    #[serde(default)]
    error: String,
}

/// Submits a user theme to the Cloudflare Worker, which opens a PR in
/// `kitsuneorg/folderfox-community` for maintainer approval.
pub fn submit_theme(req: &SubmitRequest) -> Result<SubmitResult, String> {
    let body = build_submit_payload(req)?;
    let payload = serde_json::to_string(&body).map_err(|e| e.to_string())?;
    let url = submit_url()?;
    let mut resp = agent(TIMEOUT)
        .post(&url)
        .header("User-Agent", &format!("FolderFox/{}", env!("CARGO_PKG_VERSION")))
        .header("Content-Type", "application/json")
        .config()
        .http_status_as_error(false)
        .build()
        .send(payload.as_bytes())
        .map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let mut raw = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(MAX_THEME_BYTES)
        .read_to_end(&mut raw)
        .map_err(|e| e.to_string())?;
    let parsed: SubmitResponse = serde_json::from_slice(&raw)
        .map_err(|_| trf("сервер вернул ошибку HTTP {}", &[&status]))?;
    if !parsed.ok {
        let msg = if parsed.error.is_empty() {
            format!("HTTP {status}")
        } else {
            parsed.error
        };
        return Err(msg);
    }
    let pr_url = if is_safe_pr_url(&parsed.pr_url) {
        parsed.pr_url
    } else {
        String::new()
    };
    Ok(SubmitResult {
        pr_url,
        pr_number: parsed.pr_number,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_http::{is_allowed_custom_url, sha256_hex};

    #[test]
    fn parses_catalog_index_and_skips_malformed_entries() {
        let sha = sha256_hex(b"hello");
        let raw = format!(
            r##"{{
              "version": 1,
              "themes": [
                {{
                  "id": "midnight-fox",
                  "name": "Midnight Fox",
                  "author": "kitsuneorg",
                  "dark": true,
                  "colors": ["#10141c", "#171d28", "#e6ebf5", "#94a0b8", "#273145", "#1f2838"],
                  "accent": "#e5714a",
                  "url": "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/midnight-fox.json",
                  "sha256": "{sha}",
                  "design_version": 2
                }},
                {{
                  "id": "bad",
                  "name": "Bad Hex",
                  "dark": true,
                  "colors": ["#zzzzzz", "#171d28", "#e6ebf5", "#94a0b8", "#273145", "#1f2838"],
                  "accent": "#e5714a",
                  "url": "https://example.com/bad.json",
                  "sha256": "{sha}"
                }}
              ]
            }}"##
        );
        let list = parse_catalog(&raw).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "midnight-fox");
        assert_eq!(list[0].colors[0], 0x10141c);
        assert_eq!(list[0].accent, 0xe5714a);
        assert_eq!(list[0].design_version, Some(2));

        // A rejected entry must not reserve its ID before the first valid one.
        let mut index: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let entries = index["themes"].as_array_mut().unwrap();
        let valid = entries[0].clone();
        entries[0]["accent"] = "invalid".into();
        entries.push(valid.clone());
        entries.push(valid);
        entries.last_mut().unwrap()["name"] = "Later duplicate".into();
        let list = parse_catalog_with(&index.to_string(), None).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Midnight Fox");
    }

    #[test]
    fn builds_valid_submit_payload_and_rejects_empty_name() {
        let bad = SubmitRequest {
            name: "   ".into(),
            author: "".into(),
            dark: true,
            colors: [0x10141c, 0x171d28, 0xe6ebf5, 0x94a0b8, 0x273145, 0x1f2838],
            accent: 0xe5714a,
            design: None,
        };
        assert!(build_submit_payload(&bad).is_err());

        let ok = SubmitRequest {
            name: "My Fox".into(),
            author: "qDgey".into(),
            dark: false,
            colors: [0xfcf6f8, 0xf5eaf0, 0x2b2028, 0x6e5666, 0xe3cedb, 0xeedde7],
            accent: 0xd95b8c,
            design: None,
        };
        let v = build_submit_payload(&ok).unwrap();
        assert_eq!(v["name"], "My Fox");
        assert_eq!(v["author"], "qDgey");
        assert_eq!(v["mode"], "light");
        assert_eq!(v["colors"]["accent"], "#d95b8c");
        assert!(v.get("design_version").is_none());
    }

    #[test]
    fn builds_v2_submit_payload_with_design_and_rejects_invalid_design() {
        let design = crate::design::style::DesignSpec {
            surface: Some(crate::design::style::DesignSurface {
                mode: crate::design::style::SurfaceMode::Blur,
                opacity: 0.5,
                tint_top: Some("#202830".into()),
                tint_bottom: None,
                rim: 0.2,
                solid_files: true,
                contrast_policy: crate::design::style::ContrastPolicy::Protect,
            }),
            layout: Some(crate::design::style::DesignLayout {
                radius: 8.0,
                islands_gap: 2.0,
                density: crate::design::style::Density::Compact,
                border_style: crate::design::style::BorderStyle::Crisp,
                selection_style: crate::design::style::SelectionStyle::Pill,
                tab_style: crate::design::style::DesignTabStyle::Underline,
                overlay_radius: None,
            }),
        };
        let ok = SubmitRequest {
            name: "Design Fox".into(),
            author: "ann".into(),
            dark: true,
            colors: [0x10141c, 0x171d28, 0xe6ebf5, 0x94a0b8, 0x273145, 0x1f2838],
            accent: 0xe5714a,
            design: Some(design),
        };
        let v = build_submit_payload(&ok).unwrap();
        assert_eq!(v["design_version"], 2);
        assert!(v.get("schema_version").is_none());
        assert_eq!(v["name"], "Design Fox");
        assert_eq!(v["author"], "ann");
        assert_eq!(v["mode"], "dark");
        assert_eq!(v["colors"]["bg"], "#10141c");
        assert_eq!(v["colors"]["accent"], "#e5714a");
        assert_eq!(v["surface"]["mode"], "blur");
        assert_eq!(v["surface"]["opacity"], 0.5);
        assert_eq!(v["layout"]["radius"], 8.0);
        assert_eq!(v["layout"]["tab_style"], "underline");

        let mut invalid = ok.clone();
        invalid.design = Some(crate::design::style::DesignSpec {
            layout: Some(crate::design::style::DesignLayout {
                radius: crate::design::style::MAX_RADIUS + 1.0,
                ..Default::default()
            }),
            ..Default::default()
        });
        assert!(build_submit_payload(&invalid).is_err());

        let mut invalid_opacity = ok;
        invalid_opacity.design = Some(crate::design::style::DesignSpec {
            surface: Some(crate::design::style::DesignSurface {
                opacity: 1.5,
                ..Default::default()
            }),
            ..Default::default()
        });
        assert!(build_submit_payload(&invalid_opacity).is_err());
    }

    #[test]
    fn validates_theme_and_pr_urls_strictly() {
        assert!(is_allowed_theme_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/midnight-fox.json"
        ));
        assert!(!is_allowed_theme_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/../secret.json"
        ));
        assert!(!is_allowed_theme_url(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/a.json?x=1"
        ));
        assert!(!is_allowed_theme_url("https://evil.example/a.json"));

        assert!(is_safe_pr_url("https://github.com/kitsuneorg/folderfox-community/pull/42"));
        assert!(!is_safe_pr_url("https://github.com/kitsuneorg/folderfox-community/pull/42?evil=1"));
        assert!(!is_safe_pr_url("javascript:alert(1)"));
    }

    #[test]
    fn rejects_spoofed_and_cross_origin_theme_urls() {
        assert!(is_allowed_custom_url("https://example.com/index.json"));
        assert!(is_allowed_custom_url("http://127.0.0.1:8080/index.json"));
        for bad in [
            "http://127.0.0.1.evil.com/index.json",
            "http://127.0.0.1@evil.com/index.json",
            "http://127.0.0.1:0/index.json",
            "http://localhost/index.json",
            "http://127.0.0.2/index.json",
        ] {
            assert!(!is_allowed_custom_url(bad), "{bad} should be rejected");
        }
        let custom = Some("http://127.0.0.1:8080/index.json");
        assert!(item_url_allowed("http://127.0.0.1:8080/themes/midnight-fox.json", custom));
        for bad in [
            "http://127.0.0.1.evil.com/themes/midnight-fox.json",
            "http://127.0.0.1:9090/themes/midnight-fox.json",
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/midnight-fox.json",
            "http://127.0.0.1:8080/../midnight-fox.json",
            "http://127.0.0.1:8080/themes/a.json?x=1",
        ] {
            assert!(!item_url_allowed(bad, custom), "{bad} should be rejected");
        }
        assert!(!item_url_allowed("http://127.0.0.1:8080/themes/a.json", None));
        assert!(item_url_allowed(
            "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/a.json",
            None
        ));
    }

    #[test]
    fn custom_theme_catalog_parser_rejects_cross_origin_entries() {
        let sha = sha256_hex(b"theme");
        let colors = r##"["#10141c", "#171d28", "#e6ebf5", "#94a0b8", "#273145", "#1f2838"]"##;
        let raw = format!(
            r##"{{
              "themes": [
                {{"id":"ok","name":"OK","dark":true,"colors":{colors},"accent":"#e5714a","url":"http://127.0.0.1:8080/themes/ok.json","sha256":"{sha}"}},
                {{"id":"cross","name":"Cross","dark":true,"colors":{colors},"accent":"#e5714a","url":"http://127.0.0.1:9090/themes/cross.json","sha256":"{sha}"}},
                {{"id":"official","name":"Official","dark":true,"colors":{colors},"accent":"#e5714a","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/official.json","sha256":"{sha}"}},
                {{"id":"spoof","name":"Spoof","dark":true,"colors":{colors},"accent":"#e5714a","url":"http://127.0.0.1.evil.com/themes/spoof.json","sha256":"{sha}"}}
              ]
            }}"##
        );
        let list = parse_catalog_with(&raw, Some("http://127.0.0.1:8080/index.json")).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "ok");
    }

    #[test]
    fn invalid_submit_url_override_fails_closed() {
        assert_eq!(resolve_submit_url(None).unwrap(), DEFAULT_SUBMIT_URL);
        assert_eq!(resolve_submit_url(Some("   ")).unwrap(), DEFAULT_SUBMIT_URL);
        assert_eq!(
            resolve_submit_url(Some("http://127.0.0.1:8787/submit")).unwrap(),
            "http://127.0.0.1:8787/submit"
        );
        assert!(resolve_submit_url(Some("http://evil.example/submit")).is_err());
        assert!(resolve_submit_url(Some("not-a-url")).is_err());
    }

    #[test]
    fn parses_published_at_and_rejects_invalid_values() {
        let sha = sha256_hex(b"theme");
        let colors = r##"["#10141c", "#171d28", "#e6ebf5", "#94a0b8", "#273145", "#1f2838"]"##;
        let too_long = "2026-01-01T00:00:00.000000000Z-extra";
        assert!(too_long.len() > 32);
        let raw = format!(
            r##"{{
              "themes": [
                {{"id":"valid","name":"Valid","dark":true,"colors":{colors},"accent":"#e5714a","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/valid.json","sha256":"{sha}","published_at":"  2026-12-26T10:00:00Z  "}},
                {{"id":"missing","name":"Missing","dark":true,"colors":{colors},"accent":"#e5714a","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/missing.json","sha256":"{sha}"}},
                {{"id":"long","name":"Long","dark":true,"colors":{colors},"accent":"#e5714a","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/long.json","sha256":"{sha}","published_at":"{too_long}"}},
                {{"id":"control","name":"Control","dark":true,"colors":{colors},"accent":"#e5714a","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/control.json","sha256":"{sha}","published_at":"2026-12-26\n10:00:00Z"}},
                {{"id":"blank","name":"Blank","dark":true,"colors":{colors},"accent":"#e5714a","url":"https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/blank.json","sha256":"{sha}","published_at":"   "}}
              ]
            }}"##
        );
        let list = parse_catalog_with(&raw, None).unwrap();
        assert_eq!(list.len(), 5);
        let by_id = |id: &str| list.iter().find(|t| t.id == id).unwrap();
        assert_eq!(by_id("valid").published_at.as_deref(), Some("2026-12-26T10:00:00Z"));
        assert_eq!(by_id("missing").published_at, None);
        assert_eq!(by_id("long").published_at, None);
        assert_eq!(by_id("control").published_at, None);
        assert_eq!(by_id("blank").published_at, None);
    }
}
