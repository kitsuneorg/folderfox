//! Privacy-first likes client for the official community catalogs.
//!
//! Zero telemetry, zero accounts, zero startup requests: network traffic only
//! happens when the user opens an official catalog or clicks a heart.
//! Local liked IDs live in `<config>/FolderFox/catalog-likes.json`, completely
//! separate from `appearance.json`.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::Deserialize;

use crate::i18n::{tr, trf};

pub const DEFAULT_LIKES_BASE_URL: &str = "https://folderfox-theme-submit.kitsuneorg.workers.dev";
const MAX_LIKES_BYTES: u64 = 256 * 1024;
const MAX_TOGGLE_RESPONSE_BYTES: u64 = 4 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);

/// Guards read-modify-write updates to `catalog-likes.json` so two windows in
/// the same process never clobber each other's likes.
static LOCAL_LIKES_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LikeKind {
    Theme,
    Icon,
}

impl LikeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Theme => "theme",
            Self::Icon => "icon",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CatalogSort {
    #[default]
    Popular,
    Newest,
    Name,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LikeCounts {
    #[serde(default)]
    pub themes: HashMap<String, u64>,
    #[serde(default)]
    pub icons: HashMap<String, u64>,
}

impl LikeCounts {
    pub fn get(&self, kind: LikeKind, id: &str) -> u64 {
        let map = match kind {
            LikeKind::Theme => &self.themes,
            LikeKind::Icon => &self.icons,
        };
        map.get(id).copied().unwrap_or(0)
    }

    pub fn set(&mut self, kind: LikeKind, id: &str, count: u64) {
        let map = match kind {
            LikeKind::Theme => &mut self.themes,
            LikeKind::Icon => &mut self.icons,
        };
        if count == 0 {
            map.remove(id);
        } else {
            map.insert(id.to_string(), count);
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LocalLikes {
    #[serde(default)]
    pub themes: BTreeSet<String>,
    #[serde(default)]
    pub icons: BTreeSet<String>,
}

impl LocalLikes {
    pub fn contains(&self, kind: LikeKind, id: &str) -> bool {
        let set = match kind {
            LikeKind::Theme => &self.themes,
            LikeKind::Icon => &self.icons,
        };
        set.contains(id)
    }

    pub fn set(&mut self, kind: LikeKind, id: &str, liked: bool) {
        let set = match kind {
            LikeKind::Theme => &mut self.themes,
            LikeKind::Icon => &mut self.icons,
        };
        if liked {
            set.insert(id.to_string());
        } else {
            set.remove(id);
        }
    }
}

fn valid_like_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn resolve_likes_base_url(env_val: Option<&str>) -> Result<String, String> {
    match env_val.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(DEFAULT_LIKES_BASE_URL.to_string()),
        Some(url) => {
            if !crate::catalog_http::is_allowed_custom_url(url) {
                return Err(tr("Недопустимый URL сервера лайков").to_string());
            }
            let trimmed = url.trim_end_matches('/');
            if trimmed.is_empty() || !crate::catalog_http::is_allowed_custom_url(trimmed) {
                return Err(tr("Недопустимый URL сервера лайков").to_string());
            }
            Ok(trimmed.to_string())
        }
    }
}

fn likes_base_url() -> Result<String, String> {
    let val = std::env::var("FOLDERFOX_LIKES_URL").ok();
    resolve_likes_base_url(val.as_deref())
}

fn parse_likes_response(bytes: &[u8]) -> Result<LikeCounts, String> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| trf("некорректный JSON ответа с лайками: {}", &[&e]))?;
    let Some(obj) = value.as_object() else {
        return Err(tr("некорректный формат ответа с лайками").into());
    };
    let collect = |key: &str| -> HashMap<String, u64> {
        let Some(entries) = obj.get(key).and_then(|v| v.as_object()) else {
            return HashMap::new();
        };
        entries
            .iter()
            .filter_map(|(id, raw)| {
                let count = raw.as_u64()?;
                valid_like_id(id).then(|| (id.clone(), count))
            })
            .collect()
    };
    let mut counts = LikeCounts::default();
    counts.themes = collect("themes");
    counts.icons = collect("icons");
    Ok(counts)
}

/// Fetches aggregate likes for the official theme and icon catalogs.
pub fn fetch_likes() -> Result<LikeCounts, String> {
    let base = likes_base_url()?;
    let url = format!("{base}/likes");
    let bytes = crate::catalog_http::download_bytes(&url, MAX_LIKES_BYTES, TIMEOUT)?;
    parse_likes_response(&bytes)
}

#[derive(Deserialize)]
struct ToggleResponse {
    count: u64,
}

/// Sends a single like/unlike delta to the Worker. Never auto-retries, because
/// a retried timeout could double-count a like.
pub fn toggle_like_remote(kind: LikeKind, id: &str, like: bool) -> Result<u64, String> {
    if !valid_like_id(id) {
        return Err(tr("недопустимый идентификатор лайка").into());
    }
    let base = likes_base_url()?;
    let url = format!("{base}/like");
    let payload = serde_json::json!({
        "kind": kind.as_str(),
        "id": id,
        "delta": if like { 1 } else { -1 },
    });
    let payload = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    let mut resp = crate::catalog_http::agent(TIMEOUT)
        .post(&url)
        .header("User-Agent", &format!("FolderFox/{}", env!("CARGO_PKG_VERSION")))
        .header("Content-Type", "application/json")
        .header("Cache-Control", "no-store")
        .config()
        .http_status_as_error(false)
        .build()
        .send(payload.as_bytes())
        .map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let mut raw = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(MAX_TOGGLE_RESPONSE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|e| e.to_string())?;
    if status == 429 {
        return Err(tr("Слишком много запросов, попробуйте позже").into());
    }
    if raw.len() as u64 > MAX_TOGGLE_RESPONSE_BYTES {
        return Err(tr("ответ превышает допустимый размер").into());
    }
    if !(200..300).contains(&status) {
        return Err(trf("сервер вернул ошибку HTTP {}", &[&status]));
    }
    let parsed: ToggleResponse =
        serde_json::from_slice(&raw).map_err(|_| tr("некорректный ответ сервера").to_string())?;
    Ok(parsed.count)
}

fn local_likes_path() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("catalog-likes.json"))
}

fn load_local_likes_at(path: &Path) -> LocalLikes {
    crate::util::load_json_resilient::<LocalLikes>(path)
}

/// Reads the locally liked theme/icon IDs. Missing or corrupt files become an
/// empty set (corrupt files are backed up by `load_json_resilient`).
pub fn load_local_likes() -> LocalLikes {
    local_likes_path().map_or_else(LocalLikes::default, |path| load_local_likes_at(&path))
}

/// Process-wide GPUI global holding catalog like counts, locally liked IDs,
/// in-flight locks across ALL open windows, and confirmation generations so a
/// slow earlier `GET /likes` never overwrites a newer confirmed `POST /like`.
#[derive(Default)]
pub struct LikesState {
    pub counts: LikeCounts,
    pub local: LocalLikes,
    pub local_loaded: bool,
    pub local_loading: bool,
    pub remote_loaded: bool,
    pub remote_loading: bool,
    pub busy: std::collections::HashSet<(LikeKind, String)>,
    pub confirmed_at: HashMap<(LikeKind, String), u64>,
    /// Server-confirmed local like states for this session so a subsequent disk
    /// read never loses a confirmed toggle whose earlier disk write failed.
    pub confirmed_local: HashMap<(LikeKind, String), bool>,
    pub mutation_gen: u64,
}

impl gpui_kit::Global for LikesState {}

impl LikesState {
    /// Merges freshly fetched remote counts from a `GET /likes` started at
    /// `start_gen`, preserving any `(kind, id)` confirmed after `start_gen`
    /// (including confirmed unlikes back down to `0`).
    pub fn apply_remote_snapshot(&mut self, fetched: LikeCounts, start_gen: u64) {
        self.remote_loading = false;
        self.remote_loaded = true;
        let keep_confirmed = |kind: LikeKind,
                              existing: &HashMap<String, u64>,
                              incoming: HashMap<String, u64>,
                              confirmed_at: &HashMap<(LikeKind, String), u64>|
         -> HashMap<String, u64> {
            let mut merged = incoming;
            for ((k, id), &gen_id) in confirmed_at {
                if *k == kind && gen_id > start_gen {
                    match existing.get(id) {
                        Some(&count) => {
                            merged.insert(id.clone(), count);
                        }
                        None => {
                            merged.remove(id);
                        }
                    }
                }
            }
            merged
        };
        self.counts.themes = keep_confirmed(
            LikeKind::Theme,
            &self.counts.themes,
            fetched.themes,
            &self.confirmed_at,
        );
        self.counts.icons = keep_confirmed(
            LikeKind::Icon,
            &self.counts.icons,
            fetched.icons,
            &self.confirmed_at,
        );
    }

    /// Records a server-confirmed `POST /like` result in shared process memory
    /// (even if persisting `catalog-likes.json` fails) so no window can send a
    /// duplicate `+1` during this session.
    pub fn record_confirmed(&mut self, kind: LikeKind, id: &str, liked: bool, count: u64) {
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
        self.counts.set(kind, id, count);
        self.local.set(kind, id, liked);
        self.local_loaded = true;
        let key = (kind, id.to_string());
        self.confirmed_at.insert(key.clone(), self.mutation_gen);
        self.confirmed_local.insert(key, liked);
    }

    /// Merges a disk `LocalLikes` snapshot while keeping every server-confirmed
    /// session toggle authoritative (even if an earlier disk write failed).
    pub fn merge_disk_local(&mut self, mut disk: LocalLikes) {
        for ((kind, id), &liked) in &self.confirmed_local {
            disk.set(*kind, id, liked);
        }
        self.local = disk;
        self.local_loaded = true;
    }
}

/// Applies one like/unlike to the local liked-ID file while re-reading disk
/// under a process-wide lock so concurrent windows preserve each other's IDs.
pub fn update_local_like(kind: LikeKind, id: &str, liked: bool) -> Result<LocalLikes, String> {
    let path = local_likes_path().ok_or_else(|| "no config dir".to_string())?;
    update_local_like_at(&path, kind, id, liked)
}

pub fn update_local_like_at(
    path: &Path,
    kind: LikeKind,
    id: &str,
    liked: bool,
) -> Result<LocalLikes, String> {
    let _guard = LOCAL_LIKES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut likes = load_local_likes_at(path);
    likes.set(kind, id, liked);
    crate::util::write_json_atomic(path, &likes, false).map_err(|e| e.to_string())?;
    Ok(likes)
}

fn cmp_name_ci(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

fn cmp_published_desc(a: Option<&str>, b: Option<&str>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => b.cmp(a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Deterministic catalog ordering shared by the theme and icon catalogs.
pub fn compare_catalog_items(
    sort: CatalogSort,
    a_likes: u64,
    b_likes: u64,
    a_pub: Option<&str>,
    b_pub: Option<&str>,
    a_name: &str,
    b_name: &str,
) -> Ordering {
    match sort {
        CatalogSort::Popular => b_likes
            .cmp(&a_likes)
            .then_with(|| cmp_published_desc(a_pub, b_pub))
            .then_with(|| cmp_name_ci(a_name, b_name)),
        CatalogSort::Newest => cmp_published_desc(a_pub, b_pub)
            .then_with(|| b_likes.cmp(&a_likes))
            .then_with(|| cmp_name_ci(a_name, b_name)),
        CatalogSort::Name => cmp_name_ci(a_name, b_name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_likes_path(tag: &str) -> (PathBuf, PathBuf) {
        let n = SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "folderfox-likes-{tag}-{}-{n}",
            std::process::id()
        ));
        let path = dir.join("catalog-likes.json");
        (dir, path)
    }

    #[test]
    fn parses_likes_response_and_ignores_malformed_entries() {
        let counts = parse_likes_response(
            br#"{
                "themes": {
                    "midnight-fox": 12,
                    "bad id": 3,
                    "negative": -1,
                    "string-count": "4",
                    "": 2
                },
                "icons": {
                    "my-pack": 5,
                    "too-long-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa": 9
                },
                "ignored": {"x": 1}
            }"#,
        )
        .unwrap();
        assert_eq!(counts.themes.get("midnight-fox"), Some(&12));
        assert_eq!(counts.themes.len(), 1);
        assert_eq!(counts.icons.get("my-pack"), Some(&5));
        assert_eq!(counts.icons.len(), 1);

        let empty = parse_likes_response(br#"{"themes": {}}"#).unwrap();
        assert!(empty.themes.is_empty());
        assert!(empty.icons.is_empty());

        assert!(parse_likes_response(b"not json").is_err());
        assert!(parse_likes_response(b"[]").is_err());
    }

    #[test]
    fn resolves_likes_base_url_strictly() {
        assert_eq!(resolve_likes_base_url(None).unwrap(), DEFAULT_LIKES_BASE_URL);
        assert_eq!(resolve_likes_base_url(Some("   ")).unwrap(), DEFAULT_LIKES_BASE_URL);
        assert_eq!(
            resolve_likes_base_url(Some("https://example.com///")).unwrap(),
            "https://example.com"
        );
        assert_eq!(
            resolve_likes_base_url(Some("http://127.0.0.1:8787/api/")).unwrap(),
            "http://127.0.0.1:8787/api"
        );
        for bad in [
            "http://evil.example/likes",
            "http://127.0.0.1.evil.com/likes",
            "http://127.0.0.1@evil.com/likes",
            "not-a-url",
            "ftp://example.com/likes",
            "/relative",
        ] {
            assert!(resolve_likes_base_url(Some(bad)).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn compares_catalog_items_for_every_sort_mode() {
        // Popular: likes desc, published_at desc, name asc (case-insensitive).
        assert_eq!(
            compare_catalog_items(CatalogSort::Popular, 10, 5, None, None, "B", "A"),
            Ordering::Less
        );
        assert_eq!(
            compare_catalog_items(
                CatalogSort::Popular,
                10,
                10,
                Some("2026-01-01T00:00:00Z"),
                Some("2026-02-01T00:00:00Z"),
                "A",
                "B"
            ),
            Ordering::Greater
        );
        assert_eq!(
            compare_catalog_items(CatalogSort::Popular, 10, 10, None, None, "alpha", "Beta"),
            Ordering::Less
        );
        // Missing published_at sorts after a real timestamp.
        assert_eq!(
            compare_catalog_items(CatalogSort::Popular, 1, 1, Some("2026-01-01"), None, "Z", "A"),
            Ordering::Less
        );

        // Newest: published_at desc, likes desc, name asc.
        assert_eq!(
            compare_catalog_items(
                CatalogSort::Newest,
                0,
                0,
                Some("2026-03-01T00:00:00Z"),
                Some("2026-02-01T00:00:00Z"),
                "Z",
                "A"
            ),
            Ordering::Less
        );
        assert_eq!(
            compare_catalog_items(CatalogSort::Newest, 5, 9, Some("2026-03-01"), Some("2026-03-01"), "A", "B"),
            Ordering::Greater
        );
        assert_eq!(
            compare_catalog_items(CatalogSort::Newest, 1, 1, Some("same"), Some("same"), "beta", "Alpha"),
            Ordering::Greater
        );
        assert_eq!(
            compare_catalog_items(CatalogSort::Newest, 1, 1, None, Some("2026-01-01"), "A", "Z"),
            Ordering::Greater
        );

        // Name: case-insensitive ascending, independent of likes and dates.
        assert_eq!(
            compare_catalog_items(
                CatalogSort::Name,
                0,
                999,
                Some("2020-01-01"),
                Some("2030-01-01"),
                "alpha",
                "Beta"
            ),
            Ordering::Less
        );
        assert_eq!(
            compare_catalog_items(CatalogSort::Name, 1, 1, None, None, "Same", "same"),
            Ordering::Less
        );
    }

    #[test]
    fn update_local_like_at_preserves_concurrent_writes() {
        let (dir, path) = temp_likes_path("rww");
        let first = update_local_like_at(&path, LikeKind::Theme, "midnight-fox", true).unwrap();
        assert!(first.contains(LikeKind::Theme, "midnight-fox"));
        assert!(!first.contains(LikeKind::Icon, "my-pack"));

        // Another window writes an icon while keeping the theme file content.
        let second = update_local_like_at(&path, LikeKind::Icon, "my-pack", true).unwrap();
        assert!(second.contains(LikeKind::Theme, "midnight-fox"));
        assert!(second.contains(LikeKind::Icon, "my-pack"));

        // A third window unlikes the theme; the icon like must survive.
        let third = update_local_like_at(&path, LikeKind::Theme, "midnight-fox", false).unwrap();
        assert!(!third.contains(LikeKind::Theme, "midnight-fox"));
        assert!(third.contains(LikeKind::Icon, "my-pack"));
        assert_eq!(load_local_likes_at(&path), third);

        // An external update on disk is picked up by the next read-modify-write.
        let mut external = load_local_likes_at(&path);
        external.set(LikeKind::Theme, "paper-forest", true);
        crate::util::write_json_atomic(&path, &external, false).unwrap();
        let merged = update_local_like_at(&path, LikeKind::Icon, "other-pack", true).unwrap();
        assert!(merged.contains(LikeKind::Theme, "paper-forest"));
        assert!(merged.contains(LikeKind::Icon, "my-pack"));
        assert!(merged.contains(LikeKind::Icon, "other-pack"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_remote_snapshot_does_not_overwrite_newer_confirmed_like_or_zero_unlike() {
        let mut state = LikesState::default();
        let start_gen = state.mutation_gen;
        // User confirms a like AND unlikes another item down to 0 while GET /likes is in flight.
        state.record_confirmed(LikeKind::Theme, "minimal", true, 42);
        state.record_confirmed(LikeKind::Theme, "industrial", false, 0);
        let mut stale = LikeCounts::default();
        stale.set(LikeKind::Theme, "minimal", 41);
        stale.set(LikeKind::Theme, "industrial", 1);
        stale.set(LikeKind::Theme, "tonal", 7);
        state.apply_remote_snapshot(stale, start_gen);
        assert_eq!(state.counts.get(LikeKind::Theme, "minimal"), 42);
        assert_eq!(state.counts.get(LikeKind::Theme, "industrial"), 0);
        assert_eq!(state.counts.get(LikeKind::Theme, "tonal"), 7);
        assert!(state.local.contains(LikeKind::Theme, "minimal"));

        // Merging a disk snapshot that missed an earlier failed-save confirmed like
        // must keep the confirmed session like intact.
        let mut disk = LocalLikes::default();
        disk.set(LikeKind::Icon, "other-pack", true);
        state.merge_disk_local(disk);
        assert!(state.local.contains(LikeKind::Theme, "minimal"));
        assert!(!state.local.contains(LikeKind::Theme, "industrial"));
        assert!(state.local.contains(LikeKind::Icon, "other-pack"));
    }

    #[test]
    fn missing_local_likes_file_defaults_to_empty() {
        let (dir, path) = temp_likes_path("missing");
        assert_eq!(load_local_likes_at(&path), LocalLikes::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
