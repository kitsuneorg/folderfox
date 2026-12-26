//! Cloud accounts (Nextcloud/WebDAV, Immich, Cloudreve, FTP) as folders of the
//! normal file pane.
//!
//! A location is `cloud://<account-id>/<path>` (the account may also be typed
//! by its name). Listings, downloads, uploads, deletes, renames and new
//! folders run through `folderfox-cloud` and always block: call them off the UI
//! thread. Copy/move between a cloud and a local folder (or two clouds) runs
//! as a job of the progress panel (`run_transfer`); opening a file downloads
//! it to a cache folder first (`run_fetch`).
//!
//! Never join cloud paths with `Path::join` (Windows would insert a
//! backslash): use [`join`] / [`make`].

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use folderfox_cloud::{CloudKind, CloudProfile, Op, Progress, RemoteEntry};

use crate::fs::Entry;
use crate::i18n::{tr, trf};
use crate::ops::{Conflict, FileOp, Job};

const PREFIX: &str = "cloud://";

// ------------------------------------------------------------------ paths

/// True for a `cloud://` location.
pub fn is_cloud(path: &Path) -> bool {
    path.to_str().is_some_and(|s| s.starts_with(PREFIX))
}

/// `(account, path inside the account)`; the account is an id or a name.
/// Only `/` separates: on a server `\` is an ordinary character of a name, and
/// reading `a\b` as `a/b` would delete or move another file.
pub fn parse(path: &Path) -> Option<(String, String)> {
    let (account, rel) = folderfox_cloud::parse_uri(path.to_str()?)?;
    Some((account.to_string(), rel.to_string()))
}

/// The location of `rel` inside `account` (no trailing slash).
pub fn make(account: &str, rel: &str) -> PathBuf {
    PathBuf::from(folderfox_cloud::make_uri(account, rel).trim_end_matches('/'))
}

/// The start of an account.
pub fn root_of(account: &str) -> PathBuf {
    make(account, "")
}

/// `name` inside the folder `base`.
#[allow(dead_code)]
pub fn join(base: &Path, name: &str) -> PathBuf {
    match parse(base) {
        Some((acc, rel)) => make(&acc, &if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") }),
        None => base.to_path_buf(),
    }
}

/// The folder above; none for the start of an account.
pub fn parent(path: &Path) -> Option<PathBuf> {
    let (acc, rel) = parse(path)?;
    (!rel.is_empty()).then(|| make(&acc, folderfox_cloud::split_rel(&rel).0))
}

/// Breadcrumb parts: the account label, then every folder level.
pub fn crumbs_with(path: &Path, root_label: &str) -> Vec<(String, PathBuf)> {
    let Some((acc, rel)) = parse(path) else { return Vec::new() };
    let mut out = vec![(root_label.to_string(), root_of(&acc))];
    let mut cur = String::new();
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        if !cur.is_empty() {
            cur.push('/');
        }
        cur.push_str(seg);
        out.push((seg.to_string(), make(&acc, &cur)));
    }
    out
}

pub fn crumbs(path: &Path) -> Vec<(String, PathBuf)> {
    let label = parse(path).map(|(a, _)| account_label(&a)).unwrap_or_default();
    crumbs_with(path, &label)
}

/// Tab/title text: the account name at the start, else the last segment.
pub fn display_name(path: &Path) -> String {
    match parse(path) {
        Some((acc, rel)) if rel.is_empty() => account_label(&acc),
        Some((_, rel)) => folderfox_cloud::split_rel(&rel).1.to_string(),
        None => String::new(),
    }
}

// --------------------------------------------------------------- accounts

/// What the UI needs to know about an account (no secret).
#[derive(Clone, Debug)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub kind: CloudKind,
}

static ACCOUNTS: Mutex<Option<(Instant, Vec<Account>)>> = Mutex::new(None);

/// Plugin VFS accounts use `plugin:<plugin-id>` as their account id.
pub fn plugin_vfs_id(account: &str) -> Option<&str> {
    account.strip_prefix("plugin:")
}

static PLUGIN_PREFS: std::sync::RwLock<Option<crate::plugins::Prefs>> = std::sync::RwLock::new(None);

/// Stores the plugin preferences that background cloud operations need.
pub fn set_plugin_prefs(prefs: crate::plugins::Prefs) {
    let mut guard = PLUGIN_PREFS.write().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref() == Some(&prefs) {
        return;
    }
    *guard = Some(prefs);
    drop(guard);
    invalidate_accounts();
}

fn plugin_prefs() -> crate::plugins::Prefs {
    PLUGIN_PREFS.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

fn plugin_vfs_for(key: &str) -> Option<String> {
    let id = canonical(key);
    plugin_vfs_id(&id).map(str::to_string)
}

fn current_lang() -> &'static str {
    match crate::i18n::language() {
        0 => "ru",
        2 => "de",
        3 => "zh",
        _ => "en",
    }
}

/// Forgets the cached account list (after adding or removing one).
pub fn invalidate_accounts() {
    *ACCOUNTS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Active plugin VFS accounts (without touching `clouds.json` or the keychain).
pub fn plugin_vfs_accounts() -> Vec<Account> {
    let prefs = plugin_prefs();
    let lang = current_lang();
    let mut seen = HashSet::new();
    crate::plugins::vfs_plugins(&prefs)
        .into_iter()
        .filter_map(|plugin| {
            let id = format!("plugin:{}", plugin.manifest.id);
            seen.insert(id.clone()).then(|| Account {
                id,
                name: plugin.manifest.name.get(lang).to_string(),
                kind: CloudKind::WebDav,
            })
        })
        .collect()
}

/// Accounts from `clouds.json` without touching the keychain; cached briefly.
pub fn accounts() -> Vec<Account> {
    let mut g = ACCOUNTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, list)) = g.as_ref()
        && at.elapsed() < Duration::from_secs(20)
    {
        return list.clone();
    }
    let mut list: Vec<Account> = crate::cloud_ui::load_profiles_light()
        .profiles
        .into_iter()
        .map(|p| Account { id: p.id, name: p.name, kind: p.kind })
        .collect();
    list.extend(ADHOC.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|p| Account { id: p.id.clone(), name: p.name.clone(), kind: p.kind }));
    for acc in plugin_vfs_accounts() {
        if !list.iter().any(|a| a.id == acc.id) {
            list.push(acc);
        }
    }
    *g = Some((Instant::now(), list.clone()));
    list
}

fn pick<'a>(list: &'a [Account], key: &str) -> Option<&'a Account> {
    list.iter().find(|a| a.id == key).or_else(|| list.iter().find(|a| a.name.eq_ignore_ascii_case(key)))
}

/// The account for an id or a name. Reserved `plugin:` keys never touch
/// `clouds.json` or match ordinary cloud profiles.
pub fn account(key: &str) -> Option<Account> {
    if plugin_vfs_id(key).is_some() {
        return plugin_vfs_accounts().into_iter().find(|a| a.id == key);
    }
    pick(&accounts(), key).cloned()
}

fn account_label(key: &str) -> String {
    account(key).map(|a| a.name).unwrap_or_else(|| key.to_string())
}

/// The account id for a typed id or name. Reserved `plugin:` keys stay
/// isolated from ordinary profiles even when the plugin is absent or disabled.
fn canonical(key: &str) -> String {
    if plugin_vfs_id(key).is_some() {
        return key.to_string();
    }
    account(key).map(|a| a.id).unwrap_or_else(|| key.to_string())
}

/// Whether the service can do `op` at `path` (the target folder for upload
/// and new folder, the item for delete and rename). No network access.
pub fn allows(path: &Path, op: Op) -> bool {
    let Some((acc, rel)) = parse(path) else { return false };
    if plugin_vfs_id(&canonical(&acc)).is_some() {
        return true;
    }
    account(&acc).is_none_or(|a| folderfox_cloud::supports(a.kind, op, &rel))
}

/// A folder of an Immich account that shows the library by time.
pub fn is_photo_feed(path: &Path) -> bool {
    parse(path).is_some_and(|(acc, rel)| {
        matches!(rel.trim_matches('/'), folderfox_cloud::immich::ALL_PHOTOS | "Recent")
            && account(&acc).is_some_and(|a| a.kind == CloudKind::Immich)
    })
}

/// A folder of an Immich account that holds photos: the feeds, the favourites
/// and every album.
pub fn is_photo_folder(path: &Path) -> bool {
    parse(path).is_some_and(|(acc, rel)| {
        let rel = rel.trim_matches('/');
        (matches!(rel, folderfox_cloud::immich::ALL_PHOTOS | "Recent" | "Favorites") || rel.starts_with("Albums/"))
            && account(&acc).is_some_and(|a| a.kind == CloudKind::Immich)
    })
}

/// Full profile with its secret (reads the keychain: call off the UI thread).
fn profile(key: &str) -> Result<CloudProfile, String> {
    if plugin_vfs_id(key).is_some() || plugin_vfs_id(&canonical(key)).is_some() {
        // Plugin VFS accounts never read clouds.json credentials or keychain secrets.
        return Err(tr("Плагин VFS недоступен").into());
    }
    if let Some(p) = adhoc_find(key) {
        return usable(p);
    }
    let all = crate::cloud_ui::load_profiles();
    all.profiles
        .iter()
        .find(|p| p.id == key)
        .or_else(|| all.profiles.iter().find(|p| p.name.eq_ignore_ascii_case(key)))
        .cloned()
        .ok_or_else(|| trf("Облако «{}» не найдено", &[&key]))
        .and_then(usable)
}

/// Refuses a profile whose secret could not be read from the keychain (the
/// stored blob must never be sent as a password).
pub(crate) fn usable(p: CloudProfile) -> Result<CloudProfile, String> {
    if p.secret.is_empty() && crate::cloud_ui::is_locked(&p.id) {
        return Err(trf("Пароль облака «{}» недоступен: хранилище секретов заблокировано", &[&p.name]));
    }
    if p.kind == CloudKind::Sftp {
        init_sftp();
        return apply_ssh_alias(p, &crate::sshconfig::hosts());
    }
    Ok(p)
}

// -------------------------------------------------------------------- sftp

/// Fills an SFTP account's server, port, user and key from a `~/.ssh/config`
/// alias when its server text is one (values typed in the account win), with
/// the servers its ProxyJump names. An alias with a ProxyCommand is refused:
/// connecting to its HostName directly would reach the wrong place or nothing.
pub fn apply_ssh_alias(mut p: CloudProfile, hosts: &[crate::sshconfig::SshHost]) -> Result<CloudProfile, String> {
    let (host, port) = folderfox_cloud::sftp::parse_endpoint(&p.endpoint);
    let explicit_port = p.endpoint.trim().rsplit_once(':').is_some_and(|(_, t)| t.parse::<u16>().is_ok());
    let Some(h) = hosts.iter().find(|h| h.alias.eq_ignore_ascii_case(&host)) else { return Ok(p) };
    p.jumps = jumps(h, hosts, 0)?;
    let port = if explicit_port { port } else { h.port.unwrap_or(22) };
    p.endpoint = format!("{}:{port}", h.hostname);
    if p.username.is_empty() {
        p.username = h.user.clone().unwrap_or_default();
    }
    if p.key_file.is_empty()
        && let Some(f) = &h.identity_file
    {
        p.key_file = key_path(f);
    }
    Ok(p)
}

fn key_path(f: &str) -> String {
    let home = f.strip_prefix("~/").and_then(|rest| Some(dirs::home_dir()?.join(rest).to_string_lossy().into_owned()));
    home.unwrap_or_else(|| f.to_string())
}

/// The servers on the way to `h`, the first one to connect to first.
fn jumps(
    h: &crate::sshconfig::SshHost,
    hosts: &[crate::sshconfig::SshHost],
    depth: usize,
) -> Result<Vec<folderfox_cloud::Jump>, String> {
    if !h.needs_proxy {
        return Ok(Vec::new());
    }
    let Some(list) = h.jump.as_ref().filter(|_| depth < 8) else {
        return Err(trf("Для хоста «{}» нужен ProxyCommand — не поддерживается", &[&h.alias]));
    };
    let mut out = Vec::new();
    for (i, hop) in list.split(',').map(str::trim).filter(|s| !s.is_empty()).enumerate() {
        let hop = hop.strip_prefix("ssh://").unwrap_or(hop);
        let (user, server) = hop.rsplit_once('@').unwrap_or(("", hop));
        let (host, port) = folderfox_cloud::sftp::parse_endpoint(server);
        let explicit = server.rsplit_once(':').is_some_and(|(_, t)| t.parse::<u16>().is_ok());
        let alias = hosts.iter().find(|a| a.alias.eq_ignore_ascii_case(&host));
        // The way to the first one may itself lead through others.
        if i == 0
            && let Some(a) = alias
        {
            out = jumps(a, hosts, depth + 1)?;
        }
        let port = if explicit { port } else { alias.and_then(|a| a.port).unwrap_or(22) };
        let name = alias.map_or(host.as_str(), |a| a.hostname.as_str());
        // An IPv6 address needs its brackets back.
        let name = if name.contains(':') { format!("[{name}]") } else { name.to_string() };
        out.push(folderfox_cloud::Jump {
            endpoint: format!("{name}:{port}"),
            username: if user.is_empty() { alias.and_then(|a| a.user.clone()).unwrap_or_default() } else { user.into() },
            key_file: alias.and_then(|a| a.identity_file.as_deref()).map(key_path).unwrap_or_default(),
        });
    }
    Ok(out)
}

/// A question about an unknown SFTP server waiting for the user.
pub struct HostKeyRequest {
    pub query: folderfox_cloud::sftp::HostKeyQuery,
    pub reply: std::sync::mpsc::Sender<bool>,
}

static HOSTKEY: Mutex<Vec<HostKeyRequest>> = Mutex::new(Vec::new());

/// The next pending trust question (the window shows a dialog for it).
pub fn take_hostkey_request() -> Option<HostKeyRequest> {
    let mut g = HOSTKEY.lock().unwrap_or_else(|e| e.into_inner());
    (!g.is_empty()).then(|| g.remove(0))
}

fn init_sftp() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        folderfox_cloud::sftp::set_host_key_prompt(|q| {
            let (tx, rx) = std::sync::mpsc::channel();
            HOSTKEY.lock().unwrap_or_else(|e| e.into_inner()).push(HostKeyRequest { query: q.clone(), reply: tx });
            // No answer (no window, dialog dismissed) means no.
            rx.recv_timeout(Duration::from_secs(120)).unwrap_or(false)
        });
    });
}

/// Accounts typed as `sftp://user@host/path` addresses: kept in memory only.
static ADHOC: Mutex<Vec<CloudProfile>> = Mutex::new(Vec::new());

/// The `cloud://` location for a typed `sftp://` address (Windows has no GVfs
/// for it). The login (a password in the address included) lives only in
/// memory; `~/.ssh/config` aliases, keys and the agent apply.
pub fn adhoc_sftp(text: &str) -> Option<PathBuf> {
    let u = folderfox_cloud::sftp::parse_uri(text)?;
    let base = format!("sftp-{}", short_hash(&format!("{}@{}:{}", u.user, u.host, u.port), ""));
    let endpoint = if u.port == 22 { u.host.clone() } else { format!("{}:{}", u.host, u.port) };
    let mut g = ADHOC.lock().unwrap_or_else(|e| e.into_inner());
    // The id comes from user@host:port; a different password for the same
    // address gets its own account (id + counter) instead of reusing one.
    let mut id = base.clone();
    let mut n = 1;
    loop {
        match g.iter().find(|p| p.id == id) {
            Some(p) if p.username == u.user && p.endpoint == endpoint && p.secret == u.password => break,
            Some(_) => {
                n += 1;
                id = format!("{base}-{n}");
            }
            None => {
                let name = if u.user.is_empty() { u.host.clone() } else { format!("{}@{}", u.user, u.host) };
                g.push(CloudProfile {
                    id: id.clone(),
                    name,
                    kind: CloudKind::Sftp,
                    endpoint: endpoint,
                    username: u.user.clone(),
                    secret: u.password.clone(),
                    root_path: String::new(),
                    insecure_tls: false,
                    key_file: String::new(),
                    jumps: Vec::new(),
                });
                break;
            }
        }
    }
    drop(g);
    invalidate_accounts();
    Some(make(&id, &u.path))
}

fn adhoc_find(key: &str) -> Option<CloudProfile> {
    ADHOC.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|p| p.id == key).cloned()
}

/// A readable text for an error of the cloud crate.
pub fn describe_err(e: &str) -> String {
    if folderfox_cloud::is_unsupported(e) {
        tr("Облако не поддерживает это действие здесь").into()
    } else if folderfox_cloud::is_cancelled(e) {
        tr("отменено").into()
    } else {
        crate::i18n::say(e)
    }
}

// ---------------------------------------------------------------- changes

static DIRTY_REV: AtomicU64 = AtomicU64::new(0);
static GLOBAL_DIRTY_REV: AtomicU64 = AtomicU64::new(0);
/// Last dirty revision of each account (canonical account id).
static DIRTY_ACCOUNTS: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

/// Something in one cloud account changed. Only that account's cached
/// listings are dropped; unrelated cloud panes keep their caches.
pub fn mark_dirty_accounts(accounts: &[String]) {
    if accounts.is_empty() {
        mark_dirty();
        return;
    }
    let normalized: Vec<String> = accounts.iter().map(|a| canonical(a)).collect();
    let affected: HashSet<&str> = normalized.iter().map(String::as_str).collect();
    LISTED.lock().unwrap_or_else(|e| e.into_inner())
        .retain(|(k, _, _)| !affected.contains(k.0.as_str()));
    // Keep `SEEN` intact: Immich relies on `seen_id` for ambiguous album names
    // and queued operations; `FRESH` + `resolve_by_id` already handle staleness.
    MEDIA.lock().unwrap_or_else(|e| e.into_inner())
        .retain(|(k, _)| !affected.contains(k.0.as_str()));
    let mut fresh = FRESH.lock().unwrap_or_else(|e| e.into_inner());
    if fresh.as_ref().is_some_and(|(k, _, _)| affected.contains(k.0.as_str())) {
        *fresh = None;
    }
    drop(fresh);
    let rev = DIRTY_REV.fetch_add(1, Ordering::Release) + 1;
    let mut g = DIRTY_ACCOUNTS.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(acc, _)| !affected.contains(acc.as_str()));
    for account in normalized {
        g.push((account, rev));
    }
    // Keep the table bounded: old revisions are irrelevant once seen.
    if g.len() > 256 {
        let drop = g.len() - 256;
        g.drain(..drop);
    }
}

/// Something on any cloud changed: every cloud cache is dropped.
pub fn mark_dirty() {
    LISTED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    MEDIA.lock().unwrap_or_else(|e| e.into_inner()).clear();
    *FRESH.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let rev = DIRTY_REV.fetch_add(1, Ordering::Release) + 1;
    GLOBAL_DIRTY_REV.store(rev, Ordering::Release);
    DIRTY_ACCOUNTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Monotonic revision bumped by a cloud change. Each window tracks its own
/// seen revision so multiple windows all reload independently.
pub fn dirty_revision() -> u64 {
    DIRTY_REV.load(Ordering::Acquire)
}

/// Revision for one account, so a window can reload only panes of the
/// account that changed.
#[allow(dead_code)] // windows still poll the global revision until wired
pub fn dirty_revision_for(account: &str) -> u64 {
    let id = canonical(account);
    let global = GLOBAL_DIRTY_REV.load(Ordering::Acquire);
    let per_account = DIRTY_ACCOUNTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(a, _)| a == &id)
        .map_or(0, |(_, rev)| *rev);
    per_account.max(global)
}

// ---------------------------------------------------------------- listing

type ListedKey = (String, String);
static LISTED: Mutex<Vec<(ListedKey, Instant, Vec<RemoteEntry>)>> = Mutex::new(Vec::new());
const LISTED_KEEP: usize = 24;
const LISTED_TTL: Duration = Duration::from_secs(120);

/// Remote ids of what the user was shown, per folder (no expiry: it records
/// what a path meant when it was listed). Immich names are numbered by
/// listing, so deletes and renames are checked against these ids.
type SeenDir = (ListedKey, HashMap<String, Option<String>>);
static SEEN: Mutex<Vec<SeenDir>> = Mutex::new(Vec::new());
const SEEN_KEEP: usize = 64;

fn remember_ids(key: &ListedKey, entries: &[RemoteEntry]) {
    let map: HashMap<String, Option<String>> = entries.iter().map(|e| (e.name.clone(), e.remote_id.clone())).collect();
    let mut g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(k, _)| k != key);
    if g.len() >= SEEN_KEEP {
        g.remove(0);
    }
    g.push((key.clone(), map));
}

/// The remote id the item at `rel` had when its folder was last listed.
fn seen_id(account: &str, rel: &str) -> Option<String> {
    let (dir, name) = folderfox_cloud::split_rel(rel);
    let g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let (_, map) = g.iter().find(|(k, _)| k.0 == account && k.1 == dir)?;
    map.get(name).cloned().flatten()
}

/// The id of a destination folder as listed (Immich albums only).
fn dest_id(prof: &CloudProfile, rel: &str) -> Option<String> {
    if prof.kind == CloudKind::Immich { seen_id(&prof.id, rel.trim_matches('/')) } else { None }
}

type Media = std::sync::Arc<HashMap<String, folderfox_cloud::MediaInfo>>;
/// Shapes, lengths and times of the photos in the folders listed last.
static MEDIA: Mutex<Vec<(ListedKey, Media)>> = Mutex::new(Vec::new());
const MEDIA_KEEP: usize = 8;

fn remember_media(key: &ListedKey, entries: &[RemoteEntry]) {
    let map: HashMap<String, _> = entries.iter().filter_map(|e| Some((e.name.clone(), e.media?))).collect();
    if map.is_empty() {
        return;
    }
    let mut g = MEDIA.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(k, _)| k != key);
    if g.len() >= MEDIA_KEEP {
        g.remove(0);
    }
    g.push((key.clone(), map.into()));
}

/// What the service told about the photos in the folder `dir`, by name, when
/// it was last listed. No network access.
pub fn media_of(dir: &Path) -> Option<Media> {
    let (acc, rel) = parse(dir)?;
    let rel = rel.trim_matches('/');
    let g = MEDIA.lock().unwrap_or_else(|e| e.into_inner());
    g.iter().find(|(k, _)| k.0 == acc && k.1 == rel).map(|(_, m)| m.clone())
}

/// Whether the service makes small previews itself, also of videos.
pub fn has_previews(path: &Path) -> bool {
    parse(path).and_then(|(acc, _)| account(&acc)).is_some_and(|a| a.kind == CloudKind::Immich)
}

fn remember(account: &str, dir_rel: &str, entries: &[RemoteEntry]) {
    remember_media(&(account.to_string(), dir_rel.trim_matches('/').to_string()), entries);
    remember_ids(&(account.to_string(), dir_rel.trim_matches('/').to_string()), entries);
    let mut g = LISTED.lock().unwrap_or_else(|e| e.into_inner());
    let key = (account.to_string(), dir_rel.trim_matches('/').to_string());
    g.retain(|(k, _, _)| *k != key);
    if g.len() >= LISTED_KEEP {
        g.remove(0);
    }
    g.push((key, Instant::now(), entries.to_vec()));
}

fn cached_entry(account: &str, rel: &str) -> Option<RemoteEntry> {
    let (dir, name) = folderfox_cloud::split_rel(rel);
    let g = LISTED.lock().unwrap_or_else(|e| e.into_inner());
    let (_, at, list) = g.iter().find(|(k, _, _)| k.0 == account && k.1 == dir)?;
    if at.elapsed() > LISTED_TTL {
        return None;
    }
    list.iter().find(|e| e.name == name).cloned()
}

/// The item at `rel`, from a recent listing or by listing its folder.
fn resolve_entry(prof: &CloudProfile, rel: &str) -> Result<RemoteEntry, String> {
    if prof.kind == CloudKind::Immich {
        return resolve_by_id(prof, rel);
    }
    if let Some(e) = cached_entry(&prof.id, rel) {
        return Ok(e);
    }
    let (dir, name) = folderfox_cloud::split_rel(rel);
    let list = folderfox_cloud::list(prof, dir)?;
    remember(&prof.id, dir, &list);
    list.into_iter().find(|e| e.name == name).ok_or_else(|| trf("Не найдено: {}", &[&name]))
}

static FRESH: Mutex<Option<(ListedKey, Instant, Vec<RemoteEntry>)>> = Mutex::new(None);

/// A listing no older than a few seconds (one read serves a batch of items).
fn fresh_list(prof: &CloudProfile, dir: &str) -> Result<Vec<RemoteEntry>, String> {
    let key = (prof.id.clone(), dir.trim_matches('/').to_string());
    if let Some((k, at, list)) = FRESH.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        && *k == key
        && at.elapsed() < Duration::from_secs(5)
    {
        return Ok(list.clone());
    }
    let list = folderfox_cloud::list(prof, dir)?;
    *FRESH.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, Instant::now(), list.clone()));
    Ok(list)
}

/// Immich: the item the user saw at `rel`, found again by its remote id. An
/// item that was never listed, or that is no longer there under the same
/// name, is refused rather than guessed by name.
fn resolve_by_id(prof: &CloudProfile, rel: &str) -> Result<RemoteEntry, String> {
    let (dir, name) = folderfox_cloud::split_rel(rel);
    let want = seen_id(&prof.id, rel).ok_or_else(|| trf("«{}»: элемент не найден в списке, обновите папку", &[&name]))?;
    let list = fresh_list(prof, dir)?;
    pick_by_id(&list, name, &want).ok_or_else(|| trf("«{}» изменился на сервере, обновите папку", &[&name]))
}

/// The entry with `id`, only if it still carries `name`.
fn pick_by_id(list: &[RemoteEntry], name: &str, id: &str) -> Option<RemoteEntry> {
    list.iter().find(|e| e.remote_id.as_deref() == Some(id) && e.name == name).cloned()
}

fn to_entry(account: &str, e: &RemoteEntry) -> Entry {
    let modified = e.modified_unix.filter(|&t| t > 0).map(|t| UNIX_EPOCH + Duration::from_secs(t as u64));
    let mut entry = Entry::new(e.name.clone(), e.is_dir, e.name.starts_with('.'), if e.is_dir { 0 } else { e.size }, modified);
    entry.set_full(Some(make(account, &e.rel_path)));
    entry
}

fn valid_plugin_entry_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains('\0')
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
}

/// Ensures a file written by a VFS plugin is a regular file (never a symlink)
/// and obeys an optional size cap.
fn verify_downloaded_regular_file(path: &Path, max_bytes: Option<u64>) -> Result<u64, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(tr("Плагин вернул недопустимый файл").into());
    }
    if let Some(limit) = max_bytes
        && meta.len() > limit
    {
        return Err(tr("Файл превышает допустимый размер").into());
    }
    Ok(meta.len())
}

/// Lists a cloud folder for the pane. Blocks.
pub fn list(path: &Path) -> io::Result<Vec<Entry>> {
    let (key, rel) = parse(path).ok_or_else(|| io::Error::other(tr("Некорректный адрес облака")))?;
    if let Some(pid) = plugin_vfs_for(&key) {
        let prefs = plugin_prefs();
        let rel = rel.trim_matches('/');
        let entries = crate::plugins::vfs_list(&pid, rel, &prefs).map_err(|e| io::Error::other(describe_err(&e)))?;
        let account = canonical(&key);
        return Ok(entries
            .iter()
            .filter(|e| valid_plugin_entry_name(&e.name))
            .map(|e| vfs_to_entry(&account, rel, e))
            .collect());
    }
    let prof = profile(&key).map_err(io::Error::other)?;
    let entries = folderfox_cloud::list(&prof, &rel).map_err(|e| io::Error::other(describe_err(&e)))?;
    remember(&prof.id, &rel, &entries);
    Ok(entries.iter().map(|e| to_entry(&prof.id, e)).collect())
}

fn vfs_to_entry(account: &str, dir: &str, e: &folderfox_plugin::VfsEntry) -> Entry {
    let modified = e.modified.filter(|&t| t > 0).map(|t| UNIX_EPOCH + Duration::from_secs(t as u64));
    let rel_path = join_rel(dir, &e.name);
    let mut entry = Entry::new(e.name.clone(), e.is_dir, e.name.starts_with('.'), if e.is_dir { 0 } else { e.size }, modified);
    entry.set_full(Some(make(account, &rel_path)));
    entry
}

fn vfs_remote(dir: &str, e: &folderfox_plugin::VfsEntry) -> RemoteEntry {
    RemoteEntry {
        name: e.name.clone(),
        rel_path: join_rel(dir, &e.name),
        is_dir: e.is_dir,
        size: if e.is_dir { 0 } else { e.size },
        modified_unix: e.modified,
        remote_id: None,
        thumbnail_url: None,
        parent_id: None,
        media: None,
    }
}

fn plugin_find(pid: &str, rel: &str, prefs: &crate::plugins::Prefs) -> Result<folderfox_plugin::VfsEntry, String> {
    let rel = crate::plugins::normalize_remote_path(rel, false).map_err(|e| describe_err(&e))?;
    let (dir, name) = folderfox_cloud::split_rel(&rel);
    if name.is_empty() {
        return Err(tr("Это папка").into());
    }
    let list = crate::plugins::vfs_list(pid, dir, prefs).map_err(|e| describe_err(&e))?;
    list.into_iter().find(|e| e.name == name).ok_or_else(|| trf("Не найдено: {}", &[&name]))
}

// ----------------------------------------------------------------- cache

/// A file name part that is safe on every platform.
pub fn safe_segment(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim_end_matches(['.', ' ']).to_string();
    match cleaned.as_str() {
        "" | "." | ".." => "_".to_string(),
        _ => cleaned.chars().take(120).collect(),
    }
}

/// A short stable hash of the original path (FNV-1a, 8 hex digits).
fn short_hash(account: &str, rel: &str) -> String {
    let mut h: u32 = 0x811c9dc5;
    for b in account.bytes().chain(std::iter::once(0)).chain(rel.bytes()) {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

/// Where a cloud file is kept under `base` once downloaded. Names are made
/// safe, and the file name carries a hash of the original path so that two
/// paths that clean up to the same text never share a file.
pub fn cache_path_in(base: &Path, account: &str, rel: &str) -> PathBuf {
    let mut p = base.join(safe_segment(account));
    let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    for (i, seg) in segs.iter().enumerate() {
        let clean = safe_segment(seg);
        if i + 1 < segs.len() {
            p.push(clean);
            continue;
        }
        let (stem, ext) = match clean.rfind('.') {
            Some(d) if d > 0 => (&clean[..d], &clean[d..]),
            _ => (clean.as_str(), ""),
        };
        let stem: String = stem.chars().take(100).collect();
        p.push(format!("{stem}~{}{ext}", short_hash(account, rel)));
    }
    p
}

fn cache_root() -> PathBuf {
    dirs::cache_dir()
        .map(|d| d.join("FolderFox").join("cloud"))
        .unwrap_or_else(|| std::env::temp_dir().join("folderfox-cloud"))
}

/// Whether a downloaded copy still matches the server's file.
pub fn cache_is_fresh(cached_len: u64, cached_time: Option<SystemTime>, remote_size: u64, remote_modified: Option<i64>) -> bool {
    if remote_size > 0 && cached_len != remote_size {
        return false;
    }
    match (cached_time.and_then(|t| t.duration_since(UNIX_EPOCH).ok()), remote_modified) {
        (Some(c), Some(r)) => c.as_secs() as i64 >= r,
        _ => remote_size > 0,
    }
}

// ---------------------------------------------------------- opened copies

/// In the name of a copy that was set aside because it was edited.
const EDITS_MARK: &str = ".local-edits-";

/// The note next to `copy` with the size and time it had when it was made.
fn stamp_path(copy: &Path) -> PathBuf {
    let name = copy.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    copy.with_file_name(format!(".{}.stamp", short_hash("", &name)))
}

pub fn is_stamp(name: &str) -> bool {
    name.len() == 15 && name.starts_with('.') && name.ends_with(".stamp")
}

fn stamp_of(m: &std::fs::Metadata) -> String {
    let time = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).unwrap_or_default();
    format!("{} {}", m.len(), time.as_nanos())
}

/// Switches the read-only state of a file.
fn set_read_only(path: &Path, on: bool) -> io::Result<()> {
    let mut perm = std::fs::metadata(path)?.permissions();
    #[cfg(unix)]
    if !on {
        use std::os::unix::fs::PermissionsExt as _;
        // For the owner only, not for everyone as `set_readonly(false)` does.
        perm.set_mode(perm.mode() | 0o200);
        return std::fs::set_permissions(path, perm);
    }
    perm.set_readonly(on);
    std::fs::set_permissions(path, perm)
}

/// Marks a local copy of a file that lives elsewhere (cloud, phone) before a
/// program gets it: read-only, as nothing saved to it goes back, and with a
/// note by which [`copy_edited`] tells later whether it was changed anyway.
/// `made` is how the copy looked when it was known to be unchanged.
pub fn seal_copy(copy: &Path, made: &std::fs::Metadata) {
    // Best effort: without the note or the flag (some file systems have none)
    // the copy still opens, and counts as edited rather than as unchanged.
    let _ = std::fs::write(stamp_path(copy), stamp_of(made));
    let _ = set_read_only(copy, true);
}

/// Whether a sealed copy was changed since. When in doubt, it was.
pub fn copy_edited(copy: &Path) -> bool {
    let Ok(m) = std::fs::symlink_metadata(copy) else { return true };
    if !m.is_file() {
        return true;
    }
    match std::fs::read_to_string(stamp_path(copy)) {
        Ok(stamp) => stamp != stamp_of(&m),
        // Made by a version that left no note: it gave the file the time of
        // the server, in whole seconds, which a saving program does not.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).is_none_or(|t| t.subsec_nanos() != 0)
        }
        Err(_) => true,
    }
}

/// Deletes a sealed copy, unless it was edited.
pub fn discard_copy(copy: &Path) -> bool {
    if copy_edited(copy) {
        return false;
    }
    // Windows does not delete read-only files.
    #[cfg(windows)]
    let _ = set_read_only(copy, false);
    let gone = std::fs::remove_file(copy).is_ok();
    if gone {
        let _ = std::fs::remove_file(stamp_path(copy));
    } else {
        let _ = set_read_only(copy, true);
    }
    gone
}

/// Renames an edited copy, so that the name is free for a new download.
fn set_aside(copy: &Path) -> Result<PathBuf, String> {
    let name = copy.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(d) if d > 0 => name.split_at(d),
        _ => (name.as_str(), ""),
    };
    for n in 1..10_000 {
        let to = copy.with_file_name(format!("{stem}{EDITS_MARK}{n}{ext}"));
        match folderfox_core::fsmove::rename_no_replace(copy, &to) {
            Ok(()) => {
                let _ = set_read_only(&to, false);
                return Ok(to);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", copy.display())),
        }
    }
    Err(trf("{}: слишком много изменённых копий", &[&copy.display()]))
}

/// Puts the finished download `fresh` in the place of the cached copy `dest`
/// and seals it. An edited copy is never replaced: it is set aside and its new
/// path returned, or with `keep_edits` off nothing is done at all.
fn publish_copy(fresh: &Path, dest: &Path, keep_edits: bool) -> Result<Option<PathBuf>, String> {
    // A thumbnail and an open may finish the same file at the same time.
    static PUBLISH: Mutex<()> = Mutex::new(());
    let _one = PUBLISH.lock().unwrap_or_else(|e| e.into_inner());
    // Inspect `fresh` before touching `dest` so an early error never leaves
    // `dest` writable or moved aside.
    let made = std::fs::metadata(fresh).map_err(|e| e.to_string())?;
    if !made.is_file() {
        return Err(format!("{}: {}", fresh.display(), tr("это папка, а не файл")));
    }
    let mut kept = None;
    #[cfg(windows)]
    let mut dest_was_read_only = false;
    if std::fs::symlink_metadata(dest).is_ok() {
        if copy_edited(dest) {
            if !keep_edits {
                return Err(trf("{}: файл был изменён локально", &[&dest.display()]));
            }
            kept = Some(set_aside(dest)?);
        } else {
            // Windows does not replace read-only files.
            #[cfg(windows)]
            {
                dest_was_read_only = std::fs::metadata(dest).is_ok_and(|m| m.permissions().readonly());
                let _ = set_read_only(dest, false);
            }
        }
    }
    // Sealed read-only before it gets its name; the stamp is written right
    // after the rename succeeds, so a failed rename leaves the old copy and
    // its existing stamp untouched.
    let _ = set_read_only(fresh, true);
    if let Err(e) = std::fs::rename(fresh, dest) {
        let _ = set_read_only(fresh, false);
        #[cfg(windows)]
        if dest_was_read_only {
            let _ = set_read_only(dest, true);
        }
        return Err(e.to_string());
    }
    let _ = std::fs::write(stamp_path(dest), stamp_of(&made));
    crate::history::invalidate_replaced(std::slice::from_ref(&dest.to_path_buf()));
    Ok(kept)
}

/// The cached copy at `dest` if it can be used as it is: like the file on the
/// server and not edited. Sealed again, as older versions left it writable.
fn usable_copy(dest: &Path, entry: &RemoteEntry) -> bool {
    let Ok(m) = std::fs::metadata(dest) else { return false };
    if !cache_is_fresh(m.len(), m.modified().ok(), entry.size, entry.modified_unix) || copy_edited(dest) {
        return false;
    }
    seal_copy(dest, &m);
    true
}

/// Downloads `entry` into the cache, see [`publish_copy`].
fn download_to_cache(
    prof: &CloudProfile,
    entry: &RemoteEntry,
    dest: &Path,
    keep_edits: bool,
    limit: Option<u64>,
    progress: &dyn Progress,
) -> Result<Option<PathBuf>, String> {
    let fresh = dest.with_file_name(part_name());
    download_to(prof, entry, &fresh, true, false, limit, progress)?;
    let result = publish_copy(&fresh, dest, keep_edits);
    if result.is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
    result
}

static SEQ: AtomicU64 = AtomicU64::new(1);

fn part_name() -> String {
    format!(".folderfox-cloud-{}-{}.part", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed))
}

fn sync_parent_dir(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        if let Some(parent) = path.parent() {
            let dir = std::fs::File::open(parent).map_err(|e| e.to_string())?;
            if let Err(e) = dir.sync_all() {
                // Virtual / FUSE / network filesystems may not support fsync on directories.
                let ignore = matches!(e.raw_os_error(), Some(libc::EINVAL | libc::EOPNOTSUPP | libc::EROFS | libc::EBADF));
                if !ignore {
                    return Err(e.to_string());
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Forwards progress while imposing a hard byte limit on a download.
struct LimitedProgress<'a> {
    inner: &'a dyn Progress,
    limit: u64,
}

impl Progress for LimitedProgress<'_> {
    fn bytes(&self, n: u64) {
        self.inner.bytes(n);
    }
    fn cancelled(&self) -> bool {
        self.inner.cancelled()
    }
    fn max_bytes(&self) -> Option<u64> {
        Some(self.limit)
    }
}

/// Downloads `entry` to `dest` through an exclusively created temporary file
/// next to it. When `durable` is true (used by Move), verifies exact size,
/// fsyncs the file before publication and the parent directory after.
/// `limit` stops an oversized download as soon as it crosses the limit.
fn download_to(
    prof: &CloudProfile,
    entry: &RemoteEntry,
    dest: &Path,
    overwrite: bool,
    durable: bool,
    limit: Option<u64>,
    progress: &dyn Progress,
) -> Result<(u64, LocalFileStamp), String> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let part = dest.with_file_name(part_name());
    // `download_with` creates `part` with `create_new` and cleans it up on error
    // only if it actually created it, so we never delete a pre-existing file.
    let limited = limit.map(|limit| LimitedProgress { inner: progress, limit });
    let progress: &dyn Progress = match &limited {
        Some(l) => l,
        None => progress,
    };
    folderfox_cloud::download_with(prof, entry, &part, progress)?;
    let result = (|| {
        let got = std::fs::metadata(&part).map(|m| m.len()).map_err(|e| e.to_string())?;
        if durable {
            if got != entry.size {
                return Err(trf("получено {} байт из {}", &[&got, &entry.size]));
            }
        } else if !size_matches(got, entry.size) {
            return Err(trf("получено {} байт из {}", &[&got, &entry.size]));
        }
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&part) {
            if let Some(t) = entry.modified_unix.filter(|&t| t > 0) {
                let _ = f.set_modified(UNIX_EPOCH + Duration::from_secs(t as u64));
            }
            if durable {
                f.sync_all().map_err(|e| e.to_string())?;
            }
        } else if durable {
            return Err(tr("не удалось открыть временный файл для синхронизации").into());
        }
        let part_stamp = local_file_stamp(&part).map_err(|e| e.to_string())?;
        if overwrite {
            std::fs::rename(&part, dest).map_err(|e| e.to_string())?;
            crate::history::invalidate_replaced(std::slice::from_ref(&dest.to_path_buf()));
        } else {
            folderfox_core::fsmove::rename_no_replace(&part, dest).map_err(|e| e.to_string())?;
        }
        let dest_stamp = local_file_stamp(dest).ok();
        if durable {
            sync_parent_dir(dest)?;
            if !dest_stamp.as_ref().is_some_and(|post| part_stamp.same_published_file(post)) {
                return Err(tr("файл изменился сразу после сохранения").into());
            }
        }
        Ok((got, dest_stamp.unwrap_or(part_stamp)))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// A download is complete when it has the announced size (unknown = 0).
pub fn size_matches(got: u64, announced: u64) -> bool {
    announced == 0 || got == announced
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalFileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: (i64, i64),
    #[cfg(windows)]
    written: u64,
}

impl LocalFileStamp {
    fn same_published_file(&self, after_rename: &Self) -> bool {
        if self.len != after_rename.len || self.modified != after_rename.modified {
            return false;
        }
        #[cfg(unix)]
        if self.ino != after_rename.ino {
            return false;
        }
        #[cfg(windows)]
        if self.written != after_rename.written {
            return false;
        }
        true
    }
}

fn local_file_stamp(path: &Path) -> std::io::Result<LocalFileStamp> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt as _;
    #[cfg(windows)]
    use std::os::windows::fs::MetadataExt as _;
    let m = std::fs::symlink_metadata(path)?;
    Ok(LocalFileStamp {
        len: m.len(),
        modified: m.modified().ok(),
        #[cfg(unix)]
        ino: m.ino(),
        #[cfg(unix)]
        ctime: (m.ctime(), m.ctime_nsec()),
        #[cfg(windows)]
        written: m.last_write_time(),
    })
}

/// Strict upload verification for cloud Move: exact byte match required (never accepts 0 for non-empty files).
fn verify_remote_entry_size(found: Option<&RemoteEntry>, name: &str, expected: u64) -> Result<(), String> {
    match found {
        Some(e) if e.size == expected => Ok(()),
        Some(e) => Err(trf("«{}»: на сервере {} байт вместо {}", &[&name, &e.size, &expected])),
        None => Err(trf("«{}»: загруженный файл не найден на сервере", &[&name])),
    }
}

fn plugin_thumbnail_source(key: &str, pid: &str, rel: &str) -> Option<PathBuf> {
    let account = canonical(key);
    let prefs = plugin_prefs();
    let (dir, _) = folderfox_cloud::split_rel(rel.trim_matches('/'));
    let found = plugin_find(pid, rel, &prefs).ok()?;
    if found.is_dir {
        return None;
    }
    let remote = vfs_remote(dir, &found);
    let dest = cache_path_in(&cache_root(), &account, &remote.rel_path);
    if usable_copy(&dest, &remote) {
        return Some(dest);
    }
    if !thumb_size_ok(remote.size) || (dest.exists() && copy_edited(&dest)) {
        return None;
    }
    prune_cache_once();
    let fresh = dest.with_file_name(part_name());
    if let Some(parent) = fresh.parent() {
        std::fs::create_dir_all(parent).ok()?;
    }
    if crate::plugins::vfs_download(pid, &remote.rel_path, &fresh, &prefs).is_err()
        || verify_downloaded_regular_file(&fresh, Some(THUMB_MAX_BYTES)).is_err()
    {
        let _ = std::fs::remove_file(&fresh);
        return None;
    }
    match publish_copy(&fresh, &dest, false) {
        Ok(_) => Some(dest),
        Err(_) => {
            let _ = std::fs::remove_file(&fresh);
            None
        }
    }
}

fn plugin_fetch(job: &Job, key: &str, pid: &str, rel: &str) -> Result<PathBuf, String> {
    let account = canonical(key);
    let prefs = plugin_prefs();
    let (dir, _name) = folderfox_cloud::split_rel(rel.trim_matches('/'));
    let found = plugin_find(pid, rel, &prefs)?;
    if found.is_dir {
        return Err(tr("Это папка").into());
    }
    let remote = vfs_remote(dir, &found);
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = found.name.clone();
    job.total_bytes.store(remote.size, Ordering::Relaxed);
    job.total_files.store(1, Ordering::Relaxed);
    let dest = cache_path_in(&cache_root(), &account, &remote.rel_path);
    if usable_copy(&dest, &remote) {
        job.done_bytes.store(remote.size, Ordering::Relaxed);
        return Ok(dest);
    }
    prune_cache_once();
    let fresh = dest.with_file_name(part_name());
    if let Some(parent) = fresh.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let got = match crate::plugins::vfs_download(pid, &remote.rel_path, &fresh, &prefs)
        .and_then(|()| verify_downloaded_regular_file(&fresh, None))
    {
        Ok(got) => got,
        Err(e) => {
            let _ = std::fs::remove_file(&fresh);
            return Err(describe_err(&e));
        }
    };
    if got != remote.size {
        let _ = std::fs::remove_file(&fresh);
        return Err(trf("«{}»: скачано {} байт вместо {}", &[&found.name, &got, &remote.size]));
    }
    let kept = match publish_copy(&fresh, &dest, true) {
        Ok(kept) => kept,
        Err(e) => {
            let _ = std::fs::remove_file(&fresh);
            return Err(describe_err(&e));
        }
    };
    job.done_bytes.store(remote.size, Ordering::Relaxed);
    job.done_files.fetch_add(1, Ordering::Relaxed);
    if let Some(kept) = kept {
        *job.error.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(trf("Правки «{}» не попали в облако, они сохранены в файле {}", &[&found.name, &kept.display()]));
    }
    Ok(dest)
}

/// Downloads the file at `path` into the cache (unless a fresh copy is there)
/// and returns the local path, a read-only file. A copy the user edited is
/// kept next to it, which the job tells. Sets the job's total and name. Blocks.
pub fn run_fetch(job: &Job, path: &Path) -> Result<PathBuf, String> {
    let (key, rel) = parse(path).ok_or_else(|| tr("Некорректный адрес облака").to_string())?;
    if let Some(pid) = plugin_vfs_for(&key) {
        return plugin_fetch(job, &key, &pid, &rel);
    }
    let prof = profile(&key)?;
    let entry = resolve_entry(&prof, &rel)?;
    if entry.is_dir {
        return Err(tr("Это папка").into());
    }
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = entry.name.clone();
    job.total_bytes.store(entry.size, Ordering::Relaxed);
    job.total_files.store(1, Ordering::Relaxed);
    let dest = cache_path_in(&cache_root(), &prof.id, &entry.rel_path);
    if usable_copy(&dest, &entry) {
        job.done_bytes.store(entry.size, Ordering::Relaxed);
        return Ok(dest);
    }
    prune_cache_once();
    let kept = download_to_cache(&prof, &entry, &dest, true, None, &JobProgress(job)).map_err(|e| describe_err(&e))?;
    job.done_files.fetch_add(1, Ordering::Relaxed);
    if let Some(kept) = kept {
        // The file opens all the same; the message stays in the panel.
        *job.error.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(trf("Правки «{}» не попали в облако, они сохранены в файле {}", &[&entry.name, &kept.display()]));
    }
    Ok(dest)
}

/// Whether a sibling cached copy still owns this `.stamp` note.
fn stamp_has_copy(stamp: &Path) -> bool {
    let Some(dir) = stamp.parent() else { return false };
    let Ok(items) = std::fs::read_dir(dir) else { return false };
    items.flatten().any(|item| {
        let name = item.file_name();
        let name = name.to_string_lossy();
        if is_stamp(&name) || !item.file_type().is_ok_and(|t| t.is_file()) {
            return false;
        }
        stamp_path(&item.path()) == stamp
    })
}

/// Removes cached files not touched for a week (once per run, in the
/// background). Edited copies stay.
fn prune_cache_once() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| prune_cache(&cache_root(), Duration::from_secs(7 * 24 * 3600)));
}

fn prune_cache(root: &Path, limit: Duration) {
    // Downloads of this run have the time of the server already.
    let running = format!(".folderfox-cloud-{}-", std::process::id());
    fn walk(dir: &Path, limit: Duration, opened: bool, running: &str) {
        let Ok(items) = std::fs::read_dir(dir) else { return };
        let old = |p: &Path| {
            let time = std::fs::symlink_metadata(p).and_then(|m| m.modified()).ok();
            time.and_then(|t| t.elapsed().ok()).is_some_and(|age| age > limit)
        };
        for item in items.flatten() {
            let p = item.path();
            let name = item.file_name().to_string_lossy().into_owned();
            match item.file_type() {
                Ok(t) if t.is_dir() => {
                    // Previews and halves of a transfer: no program gets them.
                    let ours = matches!(name.as_str(), ".thumbs" | ".tmp");
                    walk(&p, limit, opened && !ours, running);
                    let _ = std::fs::remove_dir(&p);
                }
                Ok(_) if !old(&p) || name.starts_with(running) => {}
                Ok(_) if !opened || name.ends_with(".part") => {
                    let _ = std::fs::remove_file(&p);
                }
                // The note goes with its file; an old note whose copy is
                // gone is cleaned up too.
                Ok(_) if is_stamp(&name) => {
                    if old(&p) && !stamp_has_copy(&p) {
                        let _ = std::fs::remove_file(&p);
                    }
                }
                Ok(_) if name.contains(EDITS_MARK) => {}
                // The file has the time of the server, the note that of the
                // last use.
                Ok(_) => {
                    let stamp = stamp_path(&p);
                    if !stamp.exists() || old(&stamp) {
                        discard_copy(&p);
                    }
                }
                Err(_) => {}
            }
        }
    }
    walk(root, limit, true, &running);
}

// -------------------------------------------------------------- thumbnails

/// Files larger than this are never downloaded just to draw a thumbnail.
pub const THUMB_MAX_BYTES: u64 = 20 << 20;
/// At most this many thumbnail downloads run at the same time.
const THUMB_PARALLEL: usize = 6;

/// Whether a file of `size` bytes may be fetched for a thumbnail (an unknown
/// size, 0, is refused: it could be anything).
pub fn thumb_size_ok(size: u64) -> bool {
    size > 0 && size <= THUMB_MAX_BYTES
}

/// A counting gate: `enter` blocks while `limit` holders are inside.
struct Gate {
    inside: Mutex<usize>,
    freed: std::sync::Condvar,
    limit: usize,
}

struct GateGuard<'a>(&'a Gate);

impl Gate {
    const fn new(limit: usize) -> Gate {
        Gate { inside: Mutex::new(0), freed: std::sync::Condvar::new(), limit }
    }

    fn enter(&self) -> GateGuard<'_> {
        let mut n = self.inside.lock().unwrap_or_else(|e| e.into_inner());
        while *n >= self.limit {
            n = self.freed.wait(n).unwrap_or_else(|e| e.into_inner());
        }
        *n += 1;
        GateGuard(self)
    }
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        *self.0.inside.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        self.0.freed.notify_one();
    }
}

static THUMB_GATE: Gate = Gate::new(THUMB_PARALLEL);

/// A local file to draw the thumbnail of the cloud image at `path` from:
/// Immich = the server's small preview, other services = the file itself
/// (only up to [`THUMB_MAX_BYTES`]), kept in the cache cloud files are opened
/// from, so opening it later reuses the copy. None on any failure. Blocks;
/// at most six run at once.
pub fn thumbnail_source(path: &Path) -> Option<PathBuf> {
    let (key, rel) = parse(path)?;
    let _slot = THUMB_GATE.enter();
    if let Some(pid) = plugin_vfs_for(&key) {
        return plugin_thumbnail_source(&key, &pid, &rel);
    }
    let prof = profile(&key).ok()?;
    let entry = resolve_entry(&prof, &rel).ok()?;
    if entry.is_dir {
        return None;
    }
    if prof.kind == CloudKind::Immich {
        let dest = cache_path_in(&cache_root().join(".thumbs"), &prof.id, &entry.rel_path);
        if std::fs::metadata(&dest).is_ok_and(|m| m.len() > 0) {
            return Some(dest);
        }
        let part = dest.with_file_name(part_name());
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).ok()?;
        }
        let done = folderfox_cloud::download_thumbnail(&prof, &entry, &part).is_ok()
            && std::fs::metadata(&part).is_ok_and(|m| m.len() > 0)
            && std::fs::rename(&part, &dest).is_ok();
        if !done {
            let _ = std::fs::remove_file(&part);
            return None;
        }
        return Some(dest);
    }
    let dest = cache_path_in(&cache_root(), &prof.id, &entry.rel_path);
    if usable_copy(&dest, &entry) {
        return Some(dest);
    }
    // No picture is worth moving the user's edits.
    if !thumb_size_ok(entry.size) || (dest.exists() && copy_edited(&dest)) {
        return None;
    }
    prune_cache_once();
    download_to_cache(&prof, &entry, &dest, false, Some(THUMB_MAX_BYTES), &folderfox_cloud::NoProgress).ok()?;
    Some(dest)
}

// ---------------------------------------------------------------- progress

/// Feeds a transfer's bytes to a job and makes pause/cancel reach it.
pub struct JobProgress<'a>(pub &'a Job);

impl Progress for JobProgress<'_> {
    fn bytes(&self, n: u64) {
        self.0.done_bytes.fetch_add(n, Ordering::Relaxed);
    }
    fn cancelled(&self) -> bool {
        !self.0.proceed()
    }
}

// --------------------------------------------------------------- clipboard

/// Cloud items copied or cut inside FolderFox, with the marker text that was
/// put on the system clipboard at the same time.
type Clip = (Vec<PathBuf>, bool, String);
static CLIP: Mutex<Option<Clip>> = Mutex::new(None);

/// The text put on the system clipboard for cloud items (the addresses).
pub fn clip_marker(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n")
}

/// Remembers cloud items copied or cut inside FolderFox (the system clipboard
/// cannot carry them); the caller also puts [`clip_marker`] there.
pub fn clip_set(paths: &[PathBuf], cut: bool) {
    *CLIP.lock().unwrap_or_else(|e| e.into_inner()) = Some((paths.to_vec(), cut, clip_marker(paths)));
}

/// True while cloud items wait on the clipboard.
pub fn clip_active() -> bool {
    CLIP.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// The remembered items, if the system clipboard still holds their marker
/// text; otherwise something else was copied meanwhile and they are dropped.
pub fn clip_take_if(system_text: Option<&str>) -> Option<(Vec<PathBuf>, bool)> {
    let mut g = CLIP.lock().unwrap_or_else(|e| e.into_inner());
    match g.as_ref() {
        Some((paths, cut, marker)) if system_text == Some(marker.as_str()) => Some((paths.clone(), *cut)),
        Some(_) => {
            *g = None;
            None
        }
        None => None,
    }
}

pub fn clip_clear() {
    *CLIP.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

// ------------------------------------------------------------ simple actions

/// Deletes items (folders with contents). Blocks; stops at the first error.
/// Progress: `step(Some(name))` runs before an item (false
/// = stop here, reported as cancelled), `step(None)` after it was deleted.
pub fn delete_paths_with(paths: &[PathBuf], step: &dyn Fn(Option<&str>) -> bool) -> Result<(), String> {
    let mut touched = Vec::new();
    let result = (|| {
        // The keychain is read once per account, not once per item.
        let mut profs: HashMap<String, CloudProfile> = HashMap::new();
        for p in paths {
            let (key, rel) = parse(p).ok_or_else(|| tr("Некорректный адрес облака").to_string())?;
            if let Some(pid) = plugin_vfs_for(&key) {
                let account = canonical(&key);
                let name = folderfox_cloud::split_rel(&rel).1.to_string();
                if !step(Some(&name)) {
                    return Err(tr("отменено").to_string());
                }
                let prefs = plugin_prefs();
                crate::plugins::vfs_delete(&pid, rel.trim_matches('/'), &prefs)
                    .map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                if !touched.contains(&account) {
                    touched.push(account);
                }
                step(None);
                continue;
            }
            if !profs.contains_key(&key) {
                profs.insert(key.clone(), profile(&key)?);
            }
            let prof = profs[&key].clone();
            if !touched.contains(&prof.id) {
                touched.push(prof.id.clone());
            }
            let name = folderfox_cloud::split_rel(&rel).1.to_string();
            if !step(Some(&name)) {
                return Err(tr("отменено").to_string());
            }
            let entry = resolve_entry(&prof, &rel).map_err(|e| format!("{name}: {}", describe_err(&e)))?;
            folderfox_cloud::delete(&prof, &entry).map_err(|e| format!("{name}: {}", describe_err(&e)))?;
            step(None);
        }
        Ok(())
    })();
    mark_dirty_accounts(&touched);
    result
}

/// Renames the item at `path` to `new_name`. Blocks.
pub fn rename_path(path: &Path, new_name: &str) -> Result<(), String> {
    if !valid_name(new_name) {
        return Err(tr("Недопустимое имя").into());
    }
    let (key, rel) = parse(path).ok_or_else(|| tr("Некорректный адрес облака").to_string())?;
    if let Some(pid) = plugin_vfs_for(&key) {
        let account = canonical(&key);
        let prefs = plugin_prefs();
        let result = crate::plugins::vfs_rename(&pid, rel.trim_matches('/'), new_name, &prefs)
            .map_err(|e| describe_err(&e));
        mark_dirty_accounts(std::slice::from_ref(&account));
        return result;
    }
    let prof = profile(&key)?;
    let result = resolve_entry(&prof, &rel)
        .and_then(|entry| folderfox_cloud::rename(&prof, &entry, new_name))
        .map_err(|e| describe_err(&e));
    mark_dirty_accounts(std::slice::from_ref(&prof.id));
    result
}

/// Creates the folder `name` inside `dir`. Blocks.
pub fn new_folder(dir: &Path, name: &str) -> Result<(), String> {
    if !valid_name(name) {
        return Err(tr("Недопустимое имя").into());
    }
    let (key, rel) = parse(dir).ok_or_else(|| tr("Некорректный адрес облака").to_string())?;
    if let Some(pid) = plugin_vfs_for(&key) {
        let account = canonical(&key);
        let prefs = plugin_prefs();
        let result = crate::plugins::vfs_mkdir(&pid, rel.trim_matches('/'), name, &prefs)
            .map_err(|e| describe_err(&e));
        mark_dirty_accounts(std::slice::from_ref(&account));
        return result;
    }
    let prof = profile(&key)?;
    let result = folderfox_cloud::mkdir(&prof, &rel, name).map_err(|e| describe_err(&e));
    mark_dirty_accounts(std::slice::from_ref(&prof.id));
    result
}

// --------------------------------------------------------------- transfers

/// True when a copy/move touches a cloud.
pub fn involves_cloud(sources: &[PathBuf], dest: &Path) -> bool {
    is_cloud(dest) || sources.iter().any(|s| is_cloud(s))
}

/// What a plain drop (no modifier) does between `sources` and `dest`
/// where a cloud is involved: moves inside one account, copies between
/// different places.
pub fn drop_is_same_account(sources: &[PathBuf], dest: &Path) -> bool {
    let Place::Remote { acc: dacc, .. } = Place::of(dest) else { return false };
    !sources.is_empty() && sources.iter().all(|s| matches!(Place::of(s), Place::Remote { acc, .. } if acc == dacc))
}

/// Explorer rules for a drop that touches a cloud: Shift moves, Ctrl copies,
/// otherwise a move inside one account and a copy anywhere else.
pub fn drop_op(same_account: bool, shift: bool, ctrl: bool) -> FileOp {
    if shift {
        FileOp::Move
    } else if ctrl || !same_account {
        FileOp::Copy
    } else {
        FileOp::Move
    }
}

/// Checks an operation that involves a cloud before it starts. `Ok(false)`:
/// nothing to do. `dest` is `None` for deletes. Places are compared by their
/// account id and path, so a name typed in place of an id does not fool it.
pub fn precheck(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> Result<bool, String> {
    let Some(dest) = dest else {
        return if sources.iter().all(|s| is_cloud(s)) {
            Ok(true)
        } else {
            Err(tr("нельзя удалить вместе облачные и обычные файлы").into())
        };
    };
    if !matches!(op, FileOp::Copy | FileOp::Move) {
        return Err(tr("для облака это действие недоступно").into());
    }
    let bad = |p: &Path| {
        !matches!(
            crate::location::Location::parse(p),
            crate::location::Location::Local(_) | crate::location::Location::Cloud { .. }
        )
    };
    if bad(dest) || sources.iter().any(|s| bad(s)) {
        return Err(tr("сюда нельзя копировать: это не папка").into());
    }
    let dp = Place::of(dest);
    let sps: Vec<Place> = sources.iter().map(|s| Place::of(s)).collect();
    if sps.iter().any(|s| place_inside(&dp, s)) {
        return Err(tr("нельзя копировать или перемещать папку в саму себя").into());
    }
    if op == FileOp::Move && sps.iter().all(|s| place_parent_is(s, &dp)) {
        return Ok(false);
    }
    Ok(true)
}

/// `name`, or `stem (2).ext`, `stem (3).ext`... until `taken` says it is free.
pub fn unique_name(taken: impl Fn(&str) -> bool, name: &str) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..).map(|n| format!("{stem} ({n}){ext}")).find(|c| !taken(c)).unwrap_or_else(|| name.to_string())
}

// ------------------------------------------------------------------ names

/// What to do with a name received from a server (or a local file about to
/// go to a server).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameFix {
    Same,
    Changed(String),
    Skip,
}

/// Names that Windows reserves for devices.
fn windows_reserved(stem: &str) -> bool {
    let up = stem.to_ascii_uppercase();
    matches!(up.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((up.starts_with("COM") || up.starts_with("LPT"))
            && up.chars().count() == 4
            && up[3..].chars().all(|c| matches!(c, '1'..='9' | '¹' | '²' | '³')))
}

/// Makes a name safe to use as one path segment. `local` names become files
/// on this machine (no separators, no drive or stream syntax on Windows, no
/// reserved device names); names for a server only lose control characters
/// and backslashes. `.`, `..`, empty names and names with NUL are skipped.
pub fn fix_name_for(name: &str, local: bool, windows: bool) -> NameFix {
    if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
        return NameFix::Skip;
    }
    let bad = |c: char| {
        c.is_control()
            || c == '/'
            || c == '\\'
            || (local && windows && matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    };
    let mut out: String = name.chars().map(|c| if bad(c) { '_' } else { c }).collect();
    if local && windows {
        out = out.trim_end_matches(['.', ' ']).to_string();
        let stem = out.split('.').next().unwrap_or("");
        if windows_reserved(stem) {
            out.insert(0, '_');
        }
        if out.is_empty() {
            return NameFix::Skip;
        }
    }
    if out == name { NameFix::Same } else { NameFix::Changed(out) }
}

pub fn fix_name(name: &str, local: bool) -> NameFix {
    fix_name_for(name, local, cfg!(windows))
}

/// A name the user may type for a new or renamed cloud item.
pub fn valid_name(name: &str) -> bool {
    !(name.trim().is_empty() || name == "." || name == ".." || name.chars().any(|c| c.is_control() || c == '/' || c == '\\'))
}

// ------------------------------------------------------------------ places

/// A folder to copy into: local or inside a cloud.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    Local(PathBuf),
    Remote { acc: String, rel: String },
}

impl Place {
    fn of(p: &Path) -> Place {
        match parse(p) {
            Some((acc, rel)) => Place::Remote { acc: canonical(&acc), rel: rel.trim_matches('/').to_string() },
            None => Place::Local(p.to_path_buf()),
        }
    }

    fn child(&self, name: &str) -> Place {
        match self {
            Place::Local(p) => Place::Local(p.join(name)),
            Place::Remote { acc, rel } => Place::Remote { acc: acc.clone(), rel: join_rel(rel, name) },
        }
    }
}

fn join_rel(dir: &str, name: &str) -> String {
    let dir = dir.trim_matches('/');
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

/// True when `dest` is `src` or lies inside it.
fn place_inside(dest: &Place, src: &Place) -> bool {
    match (dest, src) {
        (Place::Local(d), Place::Local(s)) => crate::util::path_starts_with(d, s),
        (Place::Remote { acc: da, rel: dr }, Place::Remote { acc: sa, rel: sr }) => {
            da == sa && !sr.is_empty() && (dr == sr || dr.starts_with(&format!("{sr}/")))
        }
        _ => false,
    }
}

/// True when `src` already lives directly in the folder `dest`.
fn place_parent_is(src: &Place, dest: &Place) -> bool {
    match (src, dest) {
        (Place::Local(s), Place::Local(d)) => s.parent().is_some_and(|p| crate::util::path_eq(p, d)),
        (Place::Remote { acc: sa, rel: sr }, Place::Remote { acc: da, rel: dr }) => {
            sa == da && folderfox_cloud::split_rel(sr).0 == dr
        }
        _ => false,
    }
}

/// Whether uploading `name` into `dest_rel` would hit the very item at
/// `src_rel` (same account). For FTP (`case_insensitive = true`), paths
/// differing only in case also count as the same item so moving `Docs/a.txt`
/// into `docs` on a case-insensitive server cannot delete the only copy.
fn same_remote_for(
    src_acc: &str,
    src_rel: &str,
    dest_acc: &str,
    dest_rel: &str,
    name: &str,
    case_insensitive: bool,
) -> bool {
    if src_acc != dest_acc {
        return false;
    }
    let a = src_rel.trim_matches('/');
    let b = join_rel(dest_rel, name);
    a == b || (case_insensitive && a.to_lowercase() == b.to_lowercase())
}

#[cfg(test)]
fn same_remote(src_acc: &str, src_rel: &str, dest_acc: &str, dest_rel: &str, name: &str) -> bool {
    same_remote_for(src_acc, src_rel, dest_acc, dest_rel, name, false)
}

/// Remote directory listing as exact name -> is-folder. Remote names are
/// case-sensitive, unlike local Windows names.
fn folder_names(entries: impl IntoIterator<Item = RemoteEntry>) -> HashMap<String, bool> {
    entries.into_iter().map(|e| (e.name, e.is_dir)).collect()
}

/// Whether a remote name is present in a folder listing. When `case_insensitive`
/// is true (FTP, where many servers run on Windows/FAT/exFAT), a case-only match
/// is also treated as taken so `RNTO` never silently overwrites another file.
fn folder_kind_for(names: &HashMap<String, bool>, name: &str, case_insensitive: bool) -> Option<bool> {
    if let Some(&is_dir) = names.get(name) {
        return Some(is_dir);
    }
    if case_insensitive {
        let lower = name.to_lowercase();
        return names.iter().find(|(k, _)| k.to_lowercase() == lower).map(|(_, &is_dir)| is_dir);
    }
    None
}

/// Whether an exact remote name is present in a folder listing.
fn folder_kind(names: &HashMap<String, bool>, name: &str) -> Option<bool> {
    folder_kind_for(names, name, false)
}

enum Src {
    Local(PathBuf),
    Remote { acc: String, entry: RemoteEntry },
}

enum Step {
    Dir { to: Place, name: String },
    File { from: Src, to: Place, name: String, size: u64 },
}

struct Ctx<'a> {
    job: &'a Job,
    moving: bool,
    profiles: Option<folderfox_cloud::CloudProfiles>,
    /// Exact remote names with is-folder known to exist in a cloud folder
    /// (remote paths are case-sensitive: `Docs` and `docs` differ).
    names: HashMap<(String, String), HashMap<String, bool>>,
    /// Something was left behind: source folders must stay.
    skipped: bool,
    /// What the user must be told at the end (renamed, skipped, left).
    notes: Vec<String>,
    /// Local directories planned during `plan_local` (pre-order, pruned in reverse).
    planned_local_dirs: Vec<PathBuf>,
    /// Remote directories planned during `plan_remote` (pre-order, pruned in reverse).
    planned_remote_dirs: Vec<(String, RemoteEntry)>,
    /// Remote folders already planned, so a link loop cannot plan one twice.
    visited_remote_dirs: HashSet<(String, String)>,
    /// Reported once when a backend cannot safely prune empty folders (WebDAV/Cloudreve).
    dav_prune_noted: bool,
}

impl Ctx<'_> {
    fn prof(&mut self, acc: &str) -> Result<CloudProfile, String> {
        if let Some(p) = adhoc_find(acc) {
            return usable(p);
        }
        let all = self.profiles.get_or_insert_with(crate::cloud_ui::load_profiles);
        let p = all
            .profiles
            .iter()
            .find(|p| p.id == acc)
            .cloned()
            .ok_or_else(|| trf("Облако «{}» не найдено", &[&acc]))?;
        usable(p)
    }

    /// What a cloud folder holds. A folder that does not exist is empty; any
    /// other failure is an error (it must never read as "no conflicts").
    /// Immich is not listed (it keeps duplicates apart by itself), except the
    /// list of albums.
    fn existing(&mut self, acc: &str, rel: &str) -> Result<&mut HashMap<String, bool>, String> {
        let key = (acc.to_string(), rel.to_string());
        if !self.names.contains_key(&key) {
            let prof = self.prof(acc)?;
            let mut map = HashMap::new();
            if (prof.kind != CloudKind::Immich || rel == "Albums")
                && let Some(list) = folderfox_cloud::list_existing(&prof, rel).map_err(|e| describe_err(&e))? {
                    map.extend(folder_names(list));
                }
            self.names.insert(key.clone(), map);
        }
        Ok(self.names.get_mut(&key).expect("just inserted"))
    }

    /// The name to use for `name` at the destination, or `None` to skip the
    /// item. Changes and skips are reported at the end.
    fn dest_name(&mut self, name: &str, dest: &Place) -> Option<String> {
        match fix_name(name, matches!(dest, Place::Local(_))) {
            NameFix::Same => Some(name.to_string()),
            NameFix::Changed(n) => {
                self.notes.push(format!("{name} → {n}"));
                Some(n)
            }
            NameFix::Skip => {
                self.notes.push(trf("{} (пропущено)", &[&name.escape_debug().to_string()]));
                self.skipped = true;
                None
            }
        }
    }

    fn plan_local(&mut self, path: &Path, dest: &Place, steps: &mut Vec<Step>) -> Result<(), String> {
        if !self.job.proceed() {
            return Err(tr("отменено").into());
        }
        let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let raw = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if meta.file_type().is_symlink() {
            if self.notes.len() < 50 {
                self.notes.push(trf("{} (ссылка пропущена)", &[&raw.escape_debug().to_string()]));
            }
            self.skipped = true;
            return Ok(());
        }
        if !meta.is_dir() && !meta.is_file() {
            if self.notes.len() < 50 {
                self.notes.push(trf("{} (спецфайл пропущен)", &[&raw.escape_debug().to_string()]));
            }
            self.skipped = true;
            return Ok(());
        }
        let Some(name) = self.dest_name(&raw, dest) else { return Ok(()) };
        if meta.is_dir() {
            self.planned_local_dirs.push(path.to_path_buf());
            steps.push(Step::Dir { to: dest.clone(), name: name.clone() });
            let sub = dest.child(&name);
            for item in std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))? {
                let item = item.map_err(|e| e.to_string())?;
                self.plan_local(&item.path(), &sub, steps)?;
            }
        } else {
            steps.push(Step::File { from: Src::Local(path.to_path_buf()), to: dest.clone(), name, size: meta.len() });
        }
        Ok(())
    }

    /// Maximum folder nesting planned from a cloud tree; guards against links
    /// that point back at an ancestor (SFTP servers can report link loops).
    const MAX_REMOTE_DEPTH: usize = 64;

    fn plan_remote(
        &mut self,
        acc: &str,
        entry: RemoteEntry,
        dest: &Place,
        steps: &mut Vec<Step>,
        depth: usize,
    ) -> Result<(), String> {
        if !self.job.proceed() {
            return Err(tr("отменено").into());
        }
        if entry.is_dir {
            let key = (acc.to_string(), entry.rel_path.trim_matches('/').to_string());
            if depth >= Self::MAX_REMOTE_DEPTH || !self.visited_remote_dirs.insert(key) {
                if self.notes.len() < 50 {
                    self.notes.push(trf("{} (пропущено)", &[&entry.name.escape_debug().to_string()]));
                }
                self.skipped = true;
                return Ok(());
            }
        }
        let Some(name) = self.dest_name(&entry.name, dest) else { return Ok(()) };
        if entry.is_dir {
            self.planned_remote_dirs.push((acc.to_string(), entry.clone()));
            steps.push(Step::Dir { to: dest.clone(), name: name.clone() });
            let sub = dest.child(&name);
            let prof = self.prof(acc)?;
            let children = folderfox_cloud::list(&prof, &entry.rel_path).map_err(|e| format!("{}: {}", entry.name, describe_err(&e)))?;
            for child in children {
                self.plan_remote(acc, child, &sub, steps, depth + 1)?;
            }
        } else {
            let size = entry.size;
            steps.push(Step::File { from: Src::Remote { acc: acc.to_string(), entry }, to: dest.clone(), name, size });
        }
        Ok(())
    }

    fn ensure_dir(&mut self, to: &Place, name: &str) -> Result<(), String> {
        match to {
            Place::Local(dir) => {
                let p = dir.join(name);
                match std::fs::symlink_metadata(&p) {
                    Ok(m) if m.is_dir() => Ok(()),
                    Ok(_) => Err(trf("«{}» уже существует и это не папка", &[&name])),
                    Err(_) => std::fs::create_dir_all(&p).map_err(|e| format!("{}: {e}", p.display())),
                }
            }
            Place::Remote { acc, rel } => {
                match folder_kind(self.existing(acc, rel)?, name) {
                    Some(true) => return Ok(()),
                    Some(false) => return Err(trf("«{}» уже существует и это не папка", &[&name])),
                    None => {}
                }
                let prof = self.prof(acc)?;
                folderfox_cloud::mkdir(&prof, rel, name).map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                self.existing(acc, rel)?.insert(name.to_string(), true);
                self.names.insert((acc.clone(), join_rel(rel, name)), HashMap::new());
                Ok(())
            }
        }
    }

    /// After a move, checks the uploaded file really is on the server with the exact expected size.
    /// Never treats an unknown or zero server size as matching a non-empty source file.
    fn verify_upload(&mut self, acc: &str, rel: &str, name: &str, expected: Option<u64>) -> Result<(), String> {
        let Some(expected) = expected else {
            return Err(trf("«{}»: размер исходника неизвестен, исходник сохранён", &[&name]));
        };
        let prof = self.prof(acc)?;
        let list = folderfox_cloud::list_complete(&prof, rel).map_err(|e| describe_err(&e))?;
        verify_remote_entry_size(list.iter().find(|e| e.name == name), name, expected)
    }

    fn do_file(&mut self, from: &Src, to: &Place, name: &str) -> Result<(), String> {
        let job = self.job;
        let fail = |e: String| format!("{name}: {}", describe_err(&e));
        // The item itself: a move is a no-op, a copy keeps both.
        let same = match (from, to) {
            (Src::Remote { acc, entry }, Place::Remote { acc: dacc, rel }) => {
                let ci = acc == dacc && self.prof(acc)?.kind == CloudKind::Ftp;
                same_remote_for(acc, &entry.rel_path, dacc, rel, name, ci)
            }
            _ => false,
        };
        if same && self.moving {
            job.done_files.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        // Inside one Immich library a photo is linked, not transferred (an
        // upload would return the same asset and a delete would trash it).
        if let (Src::Remote { acc, entry }, Place::Remote { acc: dacc, rel }) = (from, to)
            && acc == dacc
            && !same
        {
            let prof = self.prof(acc)?;
            if prof.kind == CloudKind::Immich {
                *job.current.lock().unwrap_or_else(|e| e.into_inner()) = name.to_string();
                folderfox_cloud::link_within(&prof, entry, rel, dest_id(&prof, rel).as_deref()).map_err(fail)?;
                if self.moving {
                    folderfox_cloud::unlink_within(&prof, entry).map_err(fail)?;
                }
                job.done_bytes.fetch_add(entry.size, Ordering::Relaxed);
                job.done_files.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
        }
        let mut target = name.to_string();
        let mut overwrite = false;
        // None: free; Some(is_folder): taken.
        let taken: Option<bool> = match to {
            Place::Local(dir) => std::fs::symlink_metadata(dir.join(name)).ok().map(|m| m.is_dir()),
            Place::Remote { acc, rel } => {
                let ci = self.prof(acc)?.kind == CloudKind::Ftp;
                folder_kind_for(self.existing(acc, rel)?, name, ci)
            }
        };
        if same {
            target = self.free_name(to, name)?;
        } else if let Some(is_folder) = taken {
            match job.decide(name) {
                // A cancel while asked also answers Skip: it is no skip.
                Conflict::Skip if job.cancel.load(Ordering::Relaxed) => return Err(tr("отменено").into()),
                Conflict::Skip => {
                    job.done_files.fetch_add(1, Ordering::Relaxed);
                    self.skipped = true;
                    return Ok(());
                }
                Conflict::Rename => target = self.free_name(to, name)?,
                Conflict::Replace if is_folder => {
                    return Err(trf("«{}» — это папка: заменить её файлом нельзя", &[&name]));
                }
                Conflict::Replace => overwrite = true,
            }
        }
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) = name.to_string();
        let progress = JobProgress(job);
        let mut verify: Option<(String, String, Option<u64>)> = None;
        let mut local_before: Option<LocalFileStamp> = None;
        let mut published_local: Option<(PathBuf, LocalFileStamp)> = None;
        match (from, to) {
            (Src::Local(p), Place::Remote { acc, rel }) => {
                let prof = self.prof(acc)?;
                let before = local_file_stamp(p).map_err(|e| format!("{}: {e}", p.display()))?;
                let len = before.len;
                local_before = Some(before);
                folderfox_cloud::put_to(&prof, p, rel, dest_id(&prof, rel).as_deref(), &target, overwrite, &progress).map_err(fail)?;
                verify = Some((acc.clone(), rel.clone(), Some(len)));
            }
            (Src::Remote { acc, entry }, Place::Local(dir)) => {
                let prof = self.prof(acc)?;
                let dest_path = dir.join(&target);
                let (_got, stamp) = download_to(&prof, entry, &dest_path, overwrite, self.moving, None, &progress).map_err(fail)?;
                if self.moving {
                    published_local = Some((dest_path, stamp));
                }
            }
            (Src::Remote { acc, entry }, Place::Remote { acc: dacc, rel }) => {
                let (sprof, dprof) = (self.prof(acc)?, self.prof(dacc)?);
                let tmp = cache_root().join(".tmp").join(part_name());
                let res = download_to(&sprof, entry, &tmp, true, false, None, &progress).and_then(|(got, _)| {
                    folderfox_cloud::put_to(&dprof, &tmp, rel, dest_id(&dprof, rel).as_deref(), &target, overwrite, &progress)?;
                    Ok(got)
                });
                let _ = std::fs::remove_file(&tmp);
                let got = res.map_err(fail)?;
                let expected = if entry.size == 0 && got > 0 { None } else { Some(got) };
                verify = Some((dacc.clone(), rel.clone(), expected));
            }
            (Src::Local(_), Place::Local(_)) => return Err(tr("для облака это действие недоступно").into()),
        }
        if self.moving
            && let Some((acc, rel, len)) = verify
        {
            self.verify_upload(&acc, &rel, &target, len).map_err(|e| format!("{name}: {e}"))?;
        }
        if let Place::Remote { acc, rel } = to {
            self.existing(acc, rel)?.insert(target, false);
        }
        job.done_files.fetch_add(1, Ordering::Relaxed);
        if self.moving {
            if !job.proceed() {
                return Err(tr("отменено").into());
            }
            match from {
                Src::Local(p) => {
                    let unchanged = local_before
                        .as_ref()
                        .is_some_and(|b| local_file_stamp(p).ok().as_ref() == Some(b));
                    if !unchanged {
                        return Err(trf(
                            "«{}» изменился во время переноса: исходник сохранён",
                            &[&crate::fs::display_name(p)],
                        ));
                    }
                    std::fs::remove_file(p).map_err(|e| format!("{}: {e}", p.display()))?;
                }
                Src::Remote { acc, entry } => {
                    if let Some((dest_p, expected)) = &published_local
                        && local_file_stamp(dest_p).ok().as_ref() != Some(expected)
                    {
                        return Err(trf("«{}» изменился после сохранения: исходник в облаке сохранён", &[&name]));
                    }
                    let prof = self.prof(acc)?;
                    folderfox_cloud::delete(&prof, entry).map_err(fail)?;
                }
            }
        }
        Ok(())
    }

    /// Moves one source item inside its account on the server (no data
    /// transfer) when the service can and nothing is in the way. `Ok(false)`:
    /// do it the slow way (copy, then delete), which also handles name
    /// conflicts and merging folders.
    fn try_server_move(&mut self, acc: &str, rel: &str, dacc: &str, drel: &str) -> Result<bool, String> {
        if acc != dacc {
            return Ok(false);
        }
        let prof = self.prof(acc)?;
        if !folderfox_cloud::can_move_within(prof.kind) {
            return Ok(false);
        }
        let entry = resolve_entry(&prof, rel).map_err(|e| describe_err(&e))?;
        let name = entry.name.clone();
        if !matches!(fix_name(&name, false), NameFix::Same) {
            return Ok(false);
        }
        let ci = prof.kind == CloudKind::Ftp;
        if same_remote_for(acc, &entry.rel_path, dacc, drel, &name, ci) {
            // Already there: a move is a no-op.
            self.job.done_files.fetch_add(1, Ordering::Relaxed);
            return Ok(true);
        }
        if folder_kind_for(self.existing(dacc, drel)?, &name, ci).is_some() {
            return Ok(false);
        }
        *self.job.current.lock().unwrap_or_else(|e| e.into_inner()) = name.clone();
        match folderfox_cloud::move_within(&prof, &entry, drel, &name) {
            Ok(()) => {}
            Err(e) if folderfox_cloud::is_unsupported(&e) => return Ok(false),
            Err(e) => return Err(format!("{name}: {}", describe_err(&e))),
        }
        self.existing(dacc, drel)?.insert(name.to_string(), entry.is_dir);
        self.job.done_files.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    /// `name`, or the first "name (2)" that is free in `to`.
    fn free_name(&mut self, to: &Place, name: &str) -> Result<String, String> {
        Ok(match to {
            Place::Local(dir) => unique_name(|n| std::fs::symlink_metadata(dir.join(n)).is_ok(), name),
            Place::Remote { acc, rel } => {
                let ci = self.prof(acc)?.kind == CloudKind::Ftp;
                let taken = self.existing(acc, rel)?.clone();
                unique_name(|n| folder_kind_for(&taken, n, ci).is_some(), name)
            }
        })
    }

    /// Removes planned cloud folders emptied by a move, bottom-up, using ONLY
    /// non-recursive empty-dir deletion (`delete_empty_dir`). Backends whose
    /// DELETE is recursive (WebDAV/Nextcloud/Cloudreve) are never pruned.
    fn prune_remote_planned(&mut self) -> Result<(), String> {
        let dirs = std::mem::take(&mut self.planned_remote_dirs);
        for (acc, entry) in dirs.into_iter().rev() {
            if !self.job.proceed() {
                return Err(tr("отменено").into());
            }
            let prof = self.prof(&acc)?;
            if prof.kind == CloudKind::Immich {
                continue;
            }
            if !folderfox_cloud::can_prune_empty_dir(prof.kind) {
                if !self.dav_prune_noted {
                    self.dav_prune_noted = true;
                    self.notes.push(
                        tr("Пустые папки на сервере оставлены (WebDAV не поддерживает безопасное удаление только пустой папки)")
                            .into(),
                    );
                }
                continue;
            }
            if folderfox_cloud::delete_empty_dir(&prof, &entry).is_err() && self.notes.len() < 50 {
                self.notes.push(trf("Папка «{}» не пуста и оставлена", &[&entry.name]));
            }
        }
        Ok(())
    }
}

// --------------------------------------------------------- plugin transfers

enum PSrc {
    Local(PathBuf),
    Plugin { pid: String, acc: String, rel: String },
    Cloud { acc: String, entry: RemoteEntry },
}

enum PStep {
    Dir { to: Place, name: String },
    File { from: PSrc, to: Place, name: String, size: u64 },
}

struct PluginTf<'a> {
    job: &'a Job,
    moving: bool,
    profs: HashMap<String, CloudProfile>,
    names: HashMap<(String, String), HashMap<String, bool>>,
    notes: Vec<String>,
    skipped: bool,
    local_src_dirs: Vec<PathBuf>,
    plugin_src_dirs: Vec<(String, String)>,
    cloud_src_dirs: Vec<(String, RemoteEntry)>,
    visited: HashSet<(String, String)>,
}

fn dest_name(notes: &mut Vec<String>, skipped: &mut bool, name: &str, dest: &Place) -> Option<String> {
    match fix_name(name, matches!(dest, Place::Local(_))) {
        NameFix::Same => Some(name.to_string()),
        NameFix::Changed(n) => {
            notes.push(format!("{name} → {n}"));
            Some(n)
        }
        NameFix::Skip => {
            notes.push(trf("{} (пропущено)", &[&name.escape_debug().to_string()]));
            *skipped = true;
            None
        }
    }
}

impl PluginTf<'_> {
    fn prof(&mut self, acc: &str) -> Result<CloudProfile, String> {
        if let Some(p) = self.profs.get(acc) {
            return Ok(p.clone());
        }
        let p = profile(acc)?;
        self.profs.insert(acc.to_string(), p.clone());
        Ok(p)
    }

    fn names_for(&mut self, to: &Place) -> Result<&mut HashMap<String, bool>, String> {
        let Place::Remote { acc, rel } = to else {
            return Err(tr("сюда нельзя копировать: это не папка").into());
        };
        let rel = rel.trim_matches('/').to_string();
        let key = (acc.clone(), rel.clone());
        if !self.names.contains_key(&key) {
            let mut map = HashMap::new();
            if let Some(pid) = plugin_vfs_id(acc) {
                let prefs = plugin_prefs();
                let list = crate::plugins::vfs_list(pid, &rel, &prefs).map_err(|e| describe_err(&e))?;
                for e in list {
                    map.insert(e.name, e.is_dir);
                }
            } else {
                let prof = self.prof(acc)?;
                if let Some(list) = folderfox_cloud::list_existing(&prof, &rel).map_err(|e| describe_err(&e))? {
                    remember(acc, &rel, &list);
                    for e in list {
                        map.insert(e.name, e.is_dir);
                    }
                }
            }
            self.names.insert(key.clone(), map);
        }
        match self.names.get_mut(&key) {
            Some(map) => Ok(map),
            None => Err(tr("сюда нельзя копировать: это не папка").into()),
        }
    }

    fn dest_kind(&mut self, to: &Place, name: &str) -> Result<Option<bool>, String> {
        match to {
            Place::Local(dir) => Ok(std::fs::symlink_metadata(dir.join(name)).ok().map(|m| m.is_dir())),
            Place::Remote { .. } => Ok(self.names_for(to)?.get(name).copied()),
        }
    }

    fn free_name(&mut self, to: &Place, name: &str) -> Result<String, String> {
        match to {
            Place::Local(dir) => Ok(unique_name(|n| std::fs::symlink_metadata(dir.join(n)).is_ok(), name)),
            Place::Remote { .. } => {
                let taken = self.names_for(to)?.clone();
                Ok(unique_name(|n| taken.contains_key(n), name))
            }
        }
    }

    fn ensure_dir(&mut self, to: &Place, name: &str) -> Result<(), String> {
        match to {
            Place::Local(dir) => {
                let p = dir.join(name);
                match std::fs::symlink_metadata(&p) {
                    Ok(m) if m.is_dir() => Ok(()),
                    Ok(_) => Err(trf("«{}» уже существует и это не папка", &[&name])),
                    Err(_) => std::fs::create_dir_all(&p).map_err(|e| format!("{}: {e}", p.display())),
                }
            }
            Place::Remote { acc, rel } => {
                match self.dest_kind(to, name)? {
                    Some(true) => return Ok(()),
                    Some(false) => return Err(trf("«{}» уже существует и это не папка", &[&name])),
                    None => {}
                }
                if let Some(pid) = plugin_vfs_id(acc) {
                    let prefs = plugin_prefs();
                    crate::plugins::vfs_mkdir(pid, rel.trim_matches('/'), name, &prefs)
                        .map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                } else {
                    let prof = self.prof(acc)?;
                    folderfox_cloud::mkdir(&prof, rel, name)
                        .map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                }
                self.names_for(to)?.insert(name.to_string(), true);
                self.names.insert((acc.clone(), join_rel(rel, name)), HashMap::new());
                Ok(())
            }
        }
    }

    fn plan_local(&mut self, path: &Path, dest: &Place, steps: &mut Vec<PStep>) -> Result<(), String> {
        if !self.job.proceed() {
            return Err(tr("отменено").into());
        }
        let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let raw = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if meta.file_type().is_symlink() {
            if self.notes.len() < 50 {
                self.notes.push(trf("{} (ссылка пропущена)", &[&raw.escape_debug().to_string()]));
            }
            self.skipped = true;
            return Ok(());
        }
        if !meta.is_dir() && !meta.is_file() {
            if self.notes.len() < 50 {
                self.notes.push(trf("{} (спецфайл пропущен)", &[&raw.escape_debug().to_string()]));
            }
            self.skipped = true;
            return Ok(());
        }
        let Some(name) = dest_name(&mut self.notes, &mut self.skipped, &raw, dest) else { return Ok(()) };
        if meta.is_dir() {
            self.local_src_dirs.push(path.to_path_buf());
            steps.push(PStep::Dir { to: dest.clone(), name: name.clone() });
            let sub = dest.child(&name);
            for item in std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))? {
                let item = item.map_err(|e| e.to_string())?;
                self.plan_local(&item.path(), &sub, steps)?;
            }
        } else {
            steps.push(PStep::File {
                from: PSrc::Local(path.to_path_buf()),
                to: dest.clone(),
                name,
                size: meta.len(),
            });
        }
        Ok(())
    }

    fn plan_plugin(
        &mut self,
        pid: &str,
        acc: &str,
        rel: &str,
        entry: folderfox_plugin::VfsEntry,
        dest: &Place,
        steps: &mut Vec<PStep>,
        depth: usize,
    ) -> Result<(), String> {
        if !self.job.proceed() {
            return Err(tr("отменено").into());
        }
        let rel = rel.trim_matches('/').to_string();
        if entry.is_dir {
            let key = (acc.to_string(), rel.clone());
            if depth >= 64 || !self.visited.insert(key) {
                if self.notes.len() < 50 {
                    self.notes.push(trf("{} (пропущено)", &[&entry.name.escape_debug().to_string()]));
                }
                self.skipped = true;
                return Ok(());
            }
        }
        if !valid_plugin_entry_name(&entry.name) {
            if self.notes.len() < 50 {
                self.notes.push(trf("{} (пропущено)", &[&entry.name.escape_debug().to_string()]));
            }
            self.skipped = true;
            return Ok(());
        }
        let Some(name) = dest_name(&mut self.notes, &mut self.skipped, &entry.name, dest) else { return Ok(()) };
        if entry.is_dir {
            self.plugin_src_dirs.push((pid.to_string(), rel.clone()));
            steps.push(PStep::Dir { to: dest.clone(), name: name.clone() });
            let sub = dest.child(&name);
            let prefs = plugin_prefs();
            let children = crate::plugins::vfs_list(pid, &rel, &prefs)
                .map_err(|e| format!("{}: {}", entry.name, describe_err(&e)))?;
            for child in children {
                if !valid_plugin_entry_name(&child.name) {
                    self.skipped = true;
                    continue;
                }
                let child_rel = join_rel(&rel, &child.name);
                self.plan_plugin(pid, acc, &child_rel, child, &sub, steps, depth + 1)?;
            }
        } else {
            steps.push(PStep::File {
                from: PSrc::Plugin { pid: pid.to_string(), acc: acc.to_string(), rel },
                to: dest.clone(),
                name,
                size: entry.size,
            });
        }
        Ok(())
    }

    fn plan_cloud(
        &mut self,
        acc: &str,
        entry: RemoteEntry,
        dest: &Place,
        steps: &mut Vec<PStep>,
        depth: usize,
    ) -> Result<(), String> {
        if !self.job.proceed() {
            return Err(tr("отменено").into());
        }
        if entry.is_dir {
            let key = (acc.to_string(), entry.rel_path.trim_matches('/').to_string());
            if depth >= 64 || !self.visited.insert(key) {
                if self.notes.len() < 50 {
                    self.notes.push(trf("{} (пропущено)", &[&entry.name.escape_debug().to_string()]));
                }
                self.skipped = true;
                return Ok(());
            }
        }
        let Some(name) = dest_name(&mut self.notes, &mut self.skipped, &entry.name, dest) else { return Ok(()) };
        if entry.is_dir {
            self.cloud_src_dirs.push((acc.to_string(), entry.clone()));
            steps.push(PStep::Dir { to: dest.clone(), name: name.clone() });
            let sub = dest.child(&name);
            let prof = self.prof(acc)?;
            let children = folderfox_cloud::list(&prof, &entry.rel_path)
                .map_err(|e| format!("{}: {}", entry.name, describe_err(&e)))?;
            for child in children {
                self.plan_cloud(acc, child, &sub, steps, depth + 1)?;
            }
        } else {
            let size = entry.size;
            steps.push(PStep::File {
                from: PSrc::Cloud { acc: acc.to_string(), entry },
                to: dest.clone(),
                name,
                size,
            });
        }
        Ok(())
    }

    fn do_file(&mut self, from: PSrc, to: &Place, name: &str, size: u64) -> Result<(), String> {
        let job = self.job;
        let prefs = plugin_prefs();
        if let PSrc::Plugin { pid: spid, acc: sacc, rel: srel } = &from
            && let Place::Remote { acc: dacc, rel: drel } = to
            && plugin_vfs_id(dacc) == Some(spid.as_str())
            && sacc == dacc
            && srel.trim_matches('/') == join_rel(drel, name).as_str()
            && self.moving
        {
            job.done_files.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        if let PSrc::Cloud { acc: sacc, entry } = &from
            && let Place::Remote { acc: dacc, rel: drel } = to
            && plugin_vfs_id(dacc).is_none()
            && self.moving
        {
            let ci = self.prof(dacc).is_ok_and(|p| p.kind == CloudKind::Ftp);
            if same_remote_for(sacc, &entry.rel_path, dacc, drel, name, ci) {
                job.done_files.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
        }
        let mut target = name.to_string();
        let mut overwrite = false;
        if let Some(is_folder) = self.dest_kind(to, name)? {
            match job.decide(name) {
                Conflict::Skip if job.cancel.load(Ordering::Relaxed) => return Err(tr("отменено").into()),
                Conflict::Skip => {
                    job.done_files.fetch_add(1, Ordering::Relaxed);
                    self.skipped = true;
                    return Ok(());
                }
                Conflict::Rename => target = self.free_name(to, name)?,
                Conflict::Replace if is_folder => {
                    return Err(trf("«{}» — это папка: заменить её файлом нельзя", &[&name]));
                }
                Conflict::Replace => overwrite = true,
            }
        }
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) = name.to_string();
        let progress = JobProgress(job);
        let fail = |e: String| format!("{name}: {}", describe_err(&e));
        let local_before = match &from {
            PSrc::Local(p) if self.moving => Some(local_file_stamp(p).map_err(|e| format!("{}: {e}", p.display()))?),
            _ => None,
        };
        let mut published_local: Option<(PathBuf, LocalFileStamp)> = None;
        let bytes: u64;
        match (&from, to) {
            (PSrc::Local(p), Place::Remote { acc, rel }) => {
                let expected = std::fs::metadata(p).map(|m| m.len()).unwrap_or(size);
                if let Some(pid) = plugin_vfs_id(acc) {
                    crate::plugins::vfs_upload(pid, p, rel.trim_matches('/'), &target, overwrite, &prefs)
                        .map_err(fail)?;
                } else {
                    let prof = self.prof(acc)?;
                    folderfox_cloud::put_to(&prof, p, rel, dest_id(&prof, rel).as_deref(), &target, overwrite, &progress)
                        .map_err(fail)?;
                }
                bytes = expected;
            }
            (PSrc::Plugin { pid, rel: srel, .. }, Place::Local(dir)) => {
                let dest_path = dir.join(&target);
                if let Some(parent) = dest_path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                let tmp = dest_path.with_file_name(part_name());
                let got = match crate::plugins::vfs_download(pid, srel, &tmp, &prefs)
                    .and_then(|()| verify_downloaded_regular_file(&tmp, None))
                {
                    Ok(got) => got,
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp);
                        return Err(fail(e));
                    }
                };
                if got != size {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(trf("«{}»: скачано {} байт вместо {}", &[&target, &got, &size]));
                }
                if self.moving
                    && let Err(e) = std::fs::OpenOptions::new().write(true).open(&tmp).and_then(|f| f.sync_all())
                {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(format!("{}: {e}", target));
                }
                let part_stamp = if self.moving {
                    match local_file_stamp(&tmp) {
                        Ok(stamp) => Some(stamp),
                        Err(e) => {
                            let _ = std::fs::remove_file(&tmp);
                            return Err(format!("{}: {e}", target));
                        }
                    }
                } else {
                    None
                };
                let placed = if overwrite {
                    std::fs::rename(&tmp, &dest_path).map_err(|e| e.to_string())
                } else {
                    folderfox_core::fsmove::rename_no_replace(&tmp, &dest_path).map_err(|e| e.to_string())
                };
                if let Err(e) = placed {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(format!("{}: {e}", target));
                }
                if self.moving {
                    sync_parent_dir(&dest_path).map_err(|e| format!("{}: {e}", target))?;
                    let dest_stamp =
                        local_file_stamp(&dest_path).map_err(|e| format!("{}: {e}", dest_path.display()))?;
                    if !part_stamp.as_ref().is_some_and(|pre| pre.same_published_file(&dest_stamp)) {
                        return Err(tr("файл изменился сразу после сохранения").into());
                    }
                    published_local = Some((dest_path.clone(), dest_stamp));
                }
                if overwrite {
                    crate::history::invalidate_replaced(std::slice::from_ref(&dest_path));
                }
                bytes = got;
            }
            (PSrc::Plugin { pid: spid, rel: srel, .. }, Place::Remote { acc: dacc, rel: drel }) => {
                let tmp = cache_root().join(".tmp").join(part_name());
                if let Some(parent) = tmp.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                let got = match crate::plugins::vfs_download(spid, srel, &tmp, &prefs)
                    .and_then(|()| verify_downloaded_regular_file(&tmp, None))
                {
                    Ok(got) => got,
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp);
                        return Err(fail(e));
                    }
                };
                if got != size {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(trf("«{}»: скачано {} байт вместо {}", &[&target, &got, &size]));
                }
                bytes = got;
                if let Some(dpid) = plugin_vfs_id(dacc) {
                    let up = crate::plugins::vfs_upload(dpid, &tmp, drel.trim_matches('/'), &target, overwrite, &prefs);
                    let _ = std::fs::remove_file(&tmp);
                    up.map_err(fail)?;
                } else {
                    let prof = self.prof(dacc)?;
                    let up = folderfox_cloud::put_to(
                        &prof,
                        &tmp,
                        drel,
                        dest_id(&prof, drel).as_deref(),
                        &target,
                        overwrite,
                        &progress,
                    );
                    let _ = std::fs::remove_file(&tmp);
                    up.map_err(fail)?;
                }
            }
            (PSrc::Cloud { acc: sacc, entry }, Place::Local(dir)) => {
                let prof = self.prof(sacc)?;
                let dest_path = dir.join(&target);
                let (got, stamp) = download_to(&prof, entry, &dest_path, overwrite, self.moving, None, &progress)
                    .map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                if self.moving {
                    published_local = Some((dest_path, stamp));
                }
                bytes = got;
            }
            (PSrc::Cloud { acc: sacc, entry }, Place::Remote { acc: dacc, rel: drel }) => {
                let prof = self.prof(sacc)?;
                let tmp = cache_root().join(".tmp").join(part_name());
                if let Some(parent) = tmp.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                if let Some(dpid) = plugin_vfs_id(dacc) {
                    let dl = download_to(&prof, entry, &tmp, true, false, None, &progress);
                    let got = match dl {
                        Ok((got, _)) => got,
                        Err(e) => {
                            let _ = std::fs::remove_file(&tmp);
                            return Err(fail(e));
                        }
                    };
                    let up = crate::plugins::vfs_upload(dpid, &tmp, drel.trim_matches('/'), &target, overwrite, &prefs);
                    let _ = std::fs::remove_file(&tmp);
                    up.map_err(fail)?;
                    bytes = got;
                } else {
                    let dprof = self.prof(dacc)?;
                    let res = download_to(&prof, entry, &tmp, true, false, None, &progress).and_then(|(got, _)| {
                        folderfox_cloud::put_to(
                            &dprof,
                            &tmp,
                            drel,
                            dest_id(&dprof, drel).as_deref(),
                            &target,
                            overwrite,
                            &progress,
                        )?;
                        Ok(got)
                    });
                    let _ = std::fs::remove_file(&tmp);
                    bytes = res.map_err(fail)?;
                }
            }
            (PSrc::Local(_), Place::Local(_)) => return Err(tr("для облака это действие недоступно").into()),
        }
        if matches!(to, Place::Remote { .. }) {
            if let Ok(map) = self.names_for(to) {
                map.insert(target.clone(), false);
            }
        }
        job.done_bytes.fetch_add(bytes, Ordering::Relaxed);
        job.done_files.fetch_add(1, Ordering::Relaxed);
        if self.moving {
            if !job.proceed() {
                return Err(tr("отменено").into());
            }
            // Verify uploaded size on remote destination before deleting the source.
            if let Place::Remote { acc: dacc, rel: drel } = to {
                if let Some(dpid) = plugin_vfs_id(dacc) {
                    let list = crate::plugins::vfs_list(dpid, drel.trim_matches('/'), &prefs)
                        .map_err(|e| format!("{target}: {}", describe_err(&e)))?;
                    let found = list
                        .iter()
                        .find(|e| !e.is_dir && e.name == target)
                        .map(|e| vfs_remote(drel.trim_matches('/'), e));
                    verify_remote_entry_size(found.as_ref(), &target, bytes)?;
                } else {
                    let dprof = self.prof(dacc)?;
                    let list = folderfox_cloud::list(&dprof, drel)
                        .map_err(|e| format!("{target}: {}", describe_err(&e)))?;
                    verify_remote_entry_size(list.iter().find(|e| e.name == target), &target, bytes)?;
                }
            }
            match &from {
                PSrc::Local(p) => {
                    let unchanged = local_before
                        .as_ref()
                        .is_some_and(|b| local_file_stamp(p).ok().as_ref() == Some(b));
                    if !unchanged {
                        return Err(trf(
                            "«{}» изменился во время переноса: исходник сохранён",
                            &[&crate::fs::display_name(p)],
                        ));
                    }
                    std::fs::remove_file(p).map_err(|e| format!("{}: {e}", p.display()))?;
                }
                PSrc::Plugin { pid, rel, .. } => {
                    if let Some((dest_p, expected)) = &published_local
                        && local_file_stamp(dest_p).ok().as_ref() != Some(expected)
                    {
                        return Err(trf("«{}» изменился после сохранения: исходник в облаке сохранён", &[&name]));
                    }
                    crate::plugins::vfs_delete(pid, rel.trim_matches('/'), &prefs)
                        .map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                }
                PSrc::Cloud { acc, entry } => {
                    if let Some((dest_p, expected)) = &published_local
                        && local_file_stamp(dest_p).ok().as_ref() != Some(expected)
                    {
                        return Err(trf("«{}» изменился после сохранения: исходник в облаке сохранён", &[&name]));
                    }
                    let prof = self.prof(acc)?;
                    folderfox_cloud::delete(&prof, entry).map_err(|e| format!("{name}: {}", describe_err(&e)))?;
                }
            }
        }
        Ok(())
    }

    fn prune_sources(&mut self) -> Result<(), String> {
        for dir in self.local_src_dirs.clone().iter().rev() {
            if !self.job.proceed() {
                return Err(tr("отменено").into());
            }
            let _ = std::fs::remove_dir(dir);
        }
        // VFS plugins expose only recursive `vfs_delete`, not an atomic
        // delete-empty-directory RPC; leave source folders intact rather than
        // risking a TOCTOU deletion of concurrently created files.
        let plugin_dirs = std::mem::take(&mut self.plugin_src_dirs);
        if !plugin_dirs.is_empty() && self.notes.len() < 50 {
            self.notes.push(
                tr("Пустые папки в плагине оставлены (нет безопасного удаления только пустой папки)")
                    .into(),
            );
        }
        let cloud_dirs = std::mem::take(&mut self.cloud_src_dirs);
        let mut dav_noted = false;
        for (acc, entry) in cloud_dirs.into_iter().rev() {
            if !self.job.proceed() {
                return Err(tr("отменено").into());
            }
            let prof = self.prof(&acc)?;
            if prof.kind == CloudKind::Immich {
                continue;
            }
            if !folderfox_cloud::can_prune_empty_dir(prof.kind) {
                if !dav_noted {
                    dav_noted = true;
                    self.notes.push(
                        tr("Пустые папки на сервере оставлены (WebDAV не поддерживает безопасное удаление только пустой папки)")
                            .into(),
                    );
                }
                continue;
            }
            if folderfox_cloud::delete_empty_dir(&prof, &entry).is_err() && self.notes.len() < 50 {
                self.notes.push(trf("Папка «{}» не пуста и оставлена", &[&entry.name]));
            }
        }
        Ok(())
    }
}

fn transfer_with_plugin_vfs(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<(), String> {
    let mut tf = PluginTf {
        job,
        moving: job.op == FileOp::Move,
        profs: HashMap::new(),
        names: HashMap::new(),
        notes: Vec::new(),
        skipped: false,
        local_src_dirs: Vec::new(),
        plugin_src_dirs: Vec::new(),
        cloud_src_dirs: Vec::new(),
        visited: HashSet::new(),
    };
    let to = Place::of(dest);
    let mut steps: Vec<PStep> = Vec::new();
    for s in sources {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        match Place::of(s) {
            Place::Local(path) => tf.plan_local(&path, &to, &mut steps)?,
            Place::Remote { acc, rel } => {
                if let Some(pid) = plugin_vfs_id(&acc) {
                    let prefs = plugin_prefs();
                    let rel = crate::plugins::normalize_remote_path(&rel, false)
                        .map_err(|e| describe_err(&e))?;
                    let (dir, name) = folderfox_cloud::split_rel(&rel);
                    if name.is_empty() {
                        return Err(tr("Это папка").into());
                    }
                    let list = crate::plugins::vfs_list(pid, dir, &prefs).map_err(|e| describe_err(&e))?;
                    let entry = list
                        .into_iter()
                        .find(|e| e.name == name)
                        .ok_or_else(|| trf("Не найдено: {}", &[&name]))?;
                    let entry_rel = join_rel(dir, &entry.name);
                    tf.plan_plugin(pid, &acc, &entry_rel, entry, &to, &mut steps, 0)?;
                } else {
                    let prof = tf.prof(&acc)?;
                    let entry = resolve_entry(&prof, &rel).map_err(|e| describe_err(&e))?;
                    tf.plan_cloud(&acc, entry, &to, &mut steps, 0)?;
                }
            }
        }
    }
    let (mut bytes, mut files) = (0u64, 0u64);
    for step in &steps {
        if let PStep::File { from, to, size, .. } = step {
            let remote_src = matches!(from, PSrc::Plugin { .. } | PSrc::Cloud { .. });
            let remote_dst = matches!(to, Place::Remote { .. });
            let hops = if remote_src && remote_dst { 2 } else { 1 };
            bytes = bytes.saturating_add(size.saturating_mul(hops));
            files += 1;
        }
    }
    job.total_bytes.store(bytes, Ordering::Relaxed);
    job.total_files.store(files, Ordering::Relaxed);
    for step in steps {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        match step {
            PStep::Dir { to, name } => tf.ensure_dir(&to, &name)?,
            PStep::File { from, to, name, size } => tf.do_file(from, &to, &name, size)?,
        }
    }
    if tf.moving && !tf.skipped {
        tf.prune_sources()?;
    }
    if tf.notes.is_empty() {
        Ok(())
    } else {
        let shown: Vec<&str> = tf.notes.iter().take(5).map(String::as_str).collect();
        let more = tf.notes.len().saturating_sub(5);
        let tail = if more > 0 { format!(" (+{more})") } else { String::new() };
        Err(trf("Готово, но: {}{}", &[&shown.join("; "), &tail]))
    }
}

/// Copies or moves between local folders and clouds as the job's work.
pub fn run_transfer(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<(), String> {
    let plugin_involved = parse(dest).is_some_and(|(a, _)| plugin_vfs_for(&a).is_some())
        || sources
            .iter()
            .any(|s| parse(s).is_some_and(|(a, _)| plugin_vfs_for(&a).is_some()));
    let result = if plugin_involved {
        transfer_with_plugin_vfs(job, sources, dest)
    } else {
        transfer(job, sources, dest)
    };
    let mut touched = Vec::new();
    for p in sources.iter().map(|p| p.as_path()).chain(std::iter::once(dest)) {
        if let Some((acc, _)) = parse(p) {
            let id = canonical(&acc);
            if !touched.contains(&id) {
                touched.push(id);
            }
        }
    }
    mark_dirty_accounts(&touched);
    result
}

fn transfer(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<(), String> {
    let mut ctx = Ctx {
        job,
        moving: job.op == FileOp::Move,
        profiles: None,
        names: HashMap::new(),
        skipped: false,
        notes: Vec::new(),
        planned_local_dirs: Vec::new(),
        planned_remote_dirs: Vec::new(),
        visited_remote_dirs: HashSet::new(),
        dav_prune_noted: false,
    };
    let to = Place::of(dest);
    // Plan: every folder to make and file to move, with the total size.
    let mut steps = Vec::new();
    // Inside one account a move is done by the server (rename), not by
    // downloading and uploading; what it cannot do goes the slow way below.
    let mut moved = 0u64;
    let mut rest: Vec<&PathBuf> = Vec::new();
    for s in sources {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        if ctx.moving
            && let (Place::Remote { acc, rel }, Place::Remote { acc: dacc, rel: drel }) = (Place::of(s), &to)
            && ctx.try_server_move(&acc, &rel, dacc, drel)?
        {
            moved += 1;
            continue;
        }
        rest.push(s);
    }
    for s in rest {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        match Place::of(s) {
            Place::Local(path) => {
                ctx.plan_local(&path, &to, &mut steps)?;
            }
            Place::Remote { acc, rel } => {
                let prof = ctx.prof(&acc)?;
                let entry = resolve_entry(&prof, &rel).map_err(|e| describe_err(&e))?;
                ctx.plan_remote(&acc, entry, &to, &mut steps, 0)?;
            }
        }
    }
    let (mut bytes, mut files) = (0u64, 0u64);
    for step in &steps {
        if let Step::File { from, to, size, .. } = step {
            let hops = if matches!((from, to), (Src::Remote { .. }, Place::Remote { .. })) { 2 } else { 1 };
            bytes = bytes.saturating_add(size.saturating_mul(hops));
            files += 1;
        }
    }
    job.total_bytes.store(bytes, Ordering::Relaxed);
    job.total_files.store(files + moved, Ordering::Relaxed);

    for step in &steps {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        match step {
            Step::Dir { to, name } => ctx.ensure_dir(to, name)?,
            Step::File { from, to, name, .. } => ctx.do_file(from, to, name)?,
        }
    }
    // A move also removes ONLY the planned source folders that are now empty,
    // deepest-first, without re-walking (so newly added subdirs are untouched)
    // and never calling recursive DELETE on cloud backends.
    if ctx.moving && !ctx.skipped {
        for dir in ctx.planned_local_dirs.iter().rev() {
            if !job.proceed() {
                return Err(tr("отменено").into());
            }
            let _ = std::fs::remove_dir(dir);
        }
        ctx.prune_remote_planned()?;
    }
    if ctx.notes.is_empty() {
        Ok(())
    } else {
        let shown: Vec<&str> = ctx.notes.iter().take(5).map(String::as_str).collect();
        let more = ctx.notes.len().saturating_sub(5);
        let tail = if more > 0 { format!(" (+{more})") } else { String::new() };
        Err(trf("Готово, но: {}{}", &[&shown.join("; "), &tail]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_rules_follow_explorer() {
        // Same account: plain drag moves, Ctrl copies, Shift moves.
        assert_eq!(drop_op(true, false, false), FileOp::Move);
        assert_eq!(drop_op(true, false, true), FileOp::Copy);
        assert_eq!(drop_op(true, true, false), FileOp::Move);
        // Elsewhere: plain drag copies, Shift moves, Ctrl copies.
        assert_eq!(drop_op(false, false, false), FileOp::Copy);
        assert_eq!(drop_op(false, true, false), FileOp::Move);
        assert_eq!(drop_op(false, false, true), FileOp::Copy);
        let c = |p: &str| PathBuf::from(p);
        assert!(drop_is_same_account(&[c("cloud://a/x"), c("cloud://a/y/z")], &c("cloud://a/dir")));
        assert!(!drop_is_same_account(&[c("cloud://a/x"), c("cloud://b/y")], &c("cloud://a/dir")));
        assert!(!drop_is_same_account(&[c("/tmp/x")], &c("cloud://a/dir")));
        assert!(!drop_is_same_account(&[c("cloud://a/x")], &c("/tmp")));
    }

    #[test]
    fn immich_item_is_found_by_id_and_name() {
        let e = |name: &str, id: &str| RemoteEntry {
            name: name.into(),
            rel_path: format!("Recent/{name}"),
            is_dir: false,
            size: 0,
            modified_unix: None,
            remote_id: Some(id.into()),
            thumbnail_url: None,
            parent_id: None,
            media: None,
        };
        let list = vec![e("a.jpg", "1"), e("a (2).jpg", "2")];
        assert_eq!(pick_by_id(&list, "a (2).jpg", "2").unwrap().remote_id.as_deref(), Some("2"));
        // The numbering shifted: the same id is under another name now.
        assert!(pick_by_id(&list, "a.jpg", "2").is_none());
        assert!(pick_by_id(&list, "a.jpg", "9").is_none());
    }

    #[test]
    fn ssh_alias_fills_the_account() {
        use crate::sshconfig::SshHost;
        let hosts = vec![SshHost {
            alias: "nas".into(),
            hostname: "10.0.0.7".into(),
            user: Some("bob".into()),
            port: Some(2222),
            identity_file: Some("/keys/id".into()),
            has_extra: false,
            needs_proxy: false,
            jump: None,
        }];
        let base = |endpoint: &str, user: &str| CloudProfile {
            id: "a".into(),
            name: "a".into(),
            kind: CloudKind::Sftp,
            endpoint: endpoint.into(),
            username: user.into(),
            secret: String::new(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        };
        let p = apply_ssh_alias(base("NAS", ""), &hosts).unwrap();
        assert_eq!((p.endpoint.as_str(), p.username.as_str(), p.key_file.as_str()), ("10.0.0.7:2222", "bob", "/keys/id"));
        // What is typed in the account wins over the config.
        let p = apply_ssh_alias(base("nas:2200", "al"), &hosts).unwrap();
        assert_eq!((p.endpoint.as_str(), p.username.as_str()), ("10.0.0.7:2200", "al"));
        // Not an alias: untouched.
        assert_eq!(apply_ssh_alias(base("other.example", ""), &hosts).unwrap().endpoint, "other.example");
        // A ProxyCommand is refused, not connected to directly.
        let mut proxied = hosts.clone();
        proxied[0].needs_proxy = true;
        assert!(apply_ssh_alias(base("nas", ""), &proxied).unwrap_err().contains("ProxyCommand"));
        // A ProxyJump becomes the servers to go through, aliases resolved.
        proxied[0].jump = Some("al@gate:2200, inner".into());
        let host = |alias: &str, hostname: &str, jump: Option<&str>| SshHost {
            alias: alias.into(),
            hostname: hostname.into(),
            user: Some("carl".into()),
            port: None,
            identity_file: None,
            has_extra: false,
            needs_proxy: jump.is_some(),
            jump: jump.map(str::to_string),
        };
        proxied.push(host("gate", "gate.example", Some("outer.example")));
        proxied.push(host("inner", "fd00::1", None));
        let p = apply_ssh_alias(base("nas", ""), &proxied).unwrap();
        let way: Vec<(&str, &str)> = p.jumps.iter().map(|j| (j.endpoint.as_str(), j.username.as_str())).collect();
        assert_eq!(way, [("outer.example:22", ""), ("gate.example:2200", "al"), ("[fd00::1]:22", "carl")]);
        // Hosts that lead to each other do not hang it.
        proxied[1].jump = Some("gate".into());
        assert!(apply_ssh_alias(base("nas", ""), &proxied).is_err());
    }

    #[test]
    fn typed_sftp_address_becomes_a_cloud_location() {
        let p = adhoc_sftp("sftp://bob@host.example:2222/srv/data").unwrap();
        let (id, rel) = parse(&p).unwrap();
        assert!(id.starts_with("sftp-"));
        assert_eq!(rel, "srv/data");
        assert_eq!(adhoc_find(&id).unwrap().endpoint, "host.example:2222");
        // Same address, same account.
        assert_eq!(parse(&adhoc_sftp("sftp://bob@host.example:2222/x").unwrap()).unwrap().0, id);
        assert!(adhoc_sftp("ftp://h/x").is_none());
        // Another password for the same address is another account, and the
        // id never carries the password.
        let a = parse(&adhoc_sftp("sftp://amy:one@pw.example/x").unwrap()).unwrap().0;
        let b = parse(&adhoc_sftp("sftp://amy:two@pw.example/x").unwrap()).unwrap().0;
        assert_ne!(a, b);
        assert_eq!(adhoc_find(&a).unwrap().secret, "one");
        assert_eq!(adhoc_find(&b).unwrap().secret, "two");
        assert_eq!(parse(&adhoc_sftp("sftp://amy:one@pw.example/y").unwrap()).unwrap().0, a);
    }

    #[test]
    fn paths_roundtrip() {
        let root = root_of("cloud-1");
        assert_eq!(root, PathBuf::from("cloud://cloud-1"));
        assert!(is_cloud(&root) && !is_cloud(Path::new("/home/x")) && !is_cloud(Path::new("smb://nas/x")));
        let p = make("cloud-1", "Docs/My files/a b.txt");
        assert_eq!(p, PathBuf::from("cloud://cloud-1/Docs/My files/a b.txt"));
        assert_eq!(parse(&p), Some(("cloud-1".into(), "Docs/My files/a b.txt".into())));
        assert_eq!(parse(&root), Some(("cloud-1".into(), String::new())));
        assert_eq!(parse(Path::new("cloud://cloud-1/")), Some(("cloud-1".into(), String::new())));
        assert_eq!(parse(Path::new("cloud://")), None);
        assert_eq!(parse(Path::new("/tmp/x")), None);
    }

    #[test]
    fn plugin_vfs_paths_parse_as_cloud_accounts() {
        let p = PathBuf::from("cloud://plugin:rclone/gdrive/docs");
        assert!(is_cloud(&p));
        let (acc, rel) = parse(&p).unwrap();
        assert_eq!((acc.as_str(), rel.as_str()), ("plugin:rclone", "gdrive/docs"));
        assert_eq!(plugin_vfs_id(&acc), Some("rclone"));
        assert_eq!(plugin_vfs_id("cloud-1"), None);
        assert_eq!(parent(&p), Some(PathBuf::from("cloud://plugin:rclone/gdrive")));
        let crumbs = crumbs_with(&p, "Rclone");
        let names: Vec<&str> = crumbs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Rclone", "gdrive", "docs"]);
        assert_eq!(crumbs[0].1, PathBuf::from("cloud://plugin:rclone"));
        assert_eq!(crumbs[2].1, p);
        let root = PathBuf::from("cloud://plugin:rclone");
        assert_eq!(parse(&root), Some(("plugin:rclone".into(), String::new())));
        assert_eq!(parent(&root), None);
    }

    #[test]
    fn a_backslash_in_a_name_is_not_a_separator() {
        let file = |rel: &str| RemoteEntry {
            name: folderfox_cloud::split_rel(rel).1.into(),
            rel_path: rel.into(),
            is_dir: false,
            size: 1,
            modified_unix: None,
            remote_id: None,
            thumbnail_url: None,
            parent_id: None,
            media: None,
        };
        // The folder Docs holds the file `a\b`, its folder `a` another file `b`.
        remember("bs", "Docs", &[file("Docs/a\\b")]);
        remember("bs", "Docs/a", &[file("Docs/a/b")]);
        let p = to_entry("bs", &file("Docs/a\\b")).full().unwrap().clone();
        // The way of delete, rename and move: the path of the row back to the item.
        let (acc, rel) = parse(&p).unwrap();
        assert_eq!((acc.as_str(), rel.as_str()), ("bs", "Docs/a\\b"));
        assert_eq!(cached_entry(&acc, &rel).unwrap().rel_path, "Docs/a\\b");
        assert_eq!(Place::of(&p), Place::Remote { acc: "bs".into(), rel: "Docs/a\\b".into() });
        assert_eq!(parent(&p), Some(make("bs", "Docs")));
        assert_eq!(display_name(&p), "a\\b");
        assert_eq!(crumbs_with(&p, "X").len(), 3);
        assert_eq!(join(&make("bs", "Docs"), "a\\b"), p);
    }

    #[test]
    fn join_parent_and_names() {
        let root = root_of("c");
        let docs = join(&root, "Docs");
        assert_eq!(docs, PathBuf::from("cloud://c/Docs"));
        let f = join(&docs, "a.txt");
        assert_eq!(f, PathBuf::from("cloud://c/Docs/a.txt"));
        assert_eq!(parent(&f), Some(docs.clone()));
        assert_eq!(parent(&docs), Some(root.clone()));
        assert_eq!(parent(&root), None);
        assert_eq!(parent(Path::new("/tmp")), None);
    }

    #[test]
    fn breadcrumbs_start_at_the_account() {
        let c = crumbs_with(&make("c", "A/B"), "My cloud");
        let names: Vec<&str> = c.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["My cloud", "A", "B"]);
        assert_eq!(c[0].1, PathBuf::from("cloud://c"));
        assert_eq!(c[2].1, PathBuf::from("cloud://c/A/B"));
        assert_eq!(crumbs_with(&root_of("c"), "X").len(), 1);
    }

    #[test]
    fn account_lookup_by_id_or_name() {
        let list = vec![
            Account { id: "cloud-1".into(), name: "Home NC".into(), kind: CloudKind::Nextcloud },
            Account { id: "cloud-2".into(), name: "Photos".into(), kind: CloudKind::Immich },
        ];
        assert_eq!(pick(&list, "cloud-2").unwrap().name, "Photos");
        assert_eq!(pick(&list, "home nc").unwrap().id, "cloud-1");
        assert!(pick(&list, "nope").is_none());
    }

    #[test]
    fn cache_paths_are_safe_and_distinct() {
        assert_eq!(safe_segment("a:b*c?.txt"), "a_b_c_.txt");
        assert_eq!(safe_segment(".."), "_");
        assert_eq!(safe_segment("name. "), "name");
        assert_eq!(safe_segment(""), "_");
        let base = Path::new("/cache");
        let p = cache_path_in(base, "cloud-1", "Docs/../x/a:b.txt");
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("a_b~") && name.ends_with(".txt"), "{name}");
        assert_eq!(p.parent().unwrap(), Path::new("/cache").join("cloud-1").join("Docs").join("_").join("x"));
        // Two paths that clean up to the same text still get different files.
        let (a, b) = (cache_path_in(base, "c", "d/a:b.txt"), cache_path_in(base, "c", "d/a?b.txt"));
        assert_ne!(a, b);
        assert_eq!(a, cache_path_in(base, "c", "d/a:b.txt"), "stable");
        // Nothing can climb out of the cache folder.
        assert!(cache_path_in(base, "c", "../../etc/passwd").starts_with(base));
    }

    #[test]
    fn cache_freshness() {
        let t = |s: u64| Some(UNIX_EPOCH + Duration::from_secs(s));
        assert!(cache_is_fresh(10, t(200), 10, Some(100)));
        assert!(!cache_is_fresh(10, t(50), 10, Some(100)), "server file is newer");
        assert!(!cache_is_fresh(9, t(200), 10, Some(100)), "size differs");
        assert!(cache_is_fresh(10, t(200), 10, None), "size known, no date");
        assert!(!cache_is_fresh(0, None, 0, None), "nothing to compare");
        assert!(cache_is_fresh(5, t(200), 0, Some(100)), "size unknown, date ok");
    }

    /// A finished download of `text` with the server time `secs`.
    fn downloaded(dir: &Path, text: &str, secs: u64) -> PathBuf {
        let p = dir.join(part_name());
        std::fs::write(&p, text).unwrap();
        set_time(&p, UNIX_EPOCH + Duration::from_secs(secs));
        p
    }

    fn set_time(p: &Path, t: SystemTime) {
        std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
    }

    /// What a user does who insists on saving to a read-only file.
    fn edit(p: &Path, text: &str) {
        set_read_only(p, false).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn server_file(size: u64, time: i64) -> RemoteEntry {
        RemoteEntry {
            name: "a.txt".into(),
            rel_path: "a.txt".into(),
            is_dir: false,
            size,
            modified_unix: Some(time),
            remote_id: None,
            thumbnail_url: None,
            parent_id: None,
            media: None,
        }
    }

    #[test]
    fn cached_copies_are_read_only() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("a~1.txt");
        assert_eq!(publish_copy(&downloaded(d.path(), "one", 1000), &dest, true), Ok(None));
        assert!(std::fs::metadata(&dest).unwrap().permissions().readonly());
        assert!(!copy_edited(&dest) && usable_copy(&dest, &server_file(3, 1000)));
        // A newer file on the server replaces the read-only copy.
        assert!(!usable_copy(&dest, &server_file(4, 2000)));
        assert_eq!(publish_copy(&downloaded(d.path(), "more", 2000), &dest, true), Ok(None));
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "more");
        assert!(std::fs::metadata(&dest).unwrap().permissions().readonly());
        // A copy an older version left writable is sealed when it is used.
        let old = d.path().join("b~1.txt");
        std::fs::rename(downloaded(d.path(), "old", 1000), &old).unwrap();
        assert!(usable_copy(&old, &server_file(3, 1000)));
        assert!(std::fs::metadata(&old).unwrap().permissions().readonly());
    }

    #[test]
    fn failed_publish_keeps_old_copy_and_stamp() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("a~1.txt");
        publish_copy(&downloaded(d.path(), "one", 1000), &dest, true).unwrap();
        let old_stamp = std::fs::read_to_string(stamp_path(&dest)).unwrap();
        assert!(!copy_edited(&dest));

        // 1) A directory source is rejected on all platforms (Windows `MoveFileExW`
        // would otherwise allow replacing a file with a directory).
        let fresh_dir = d.path().join("fresh-dir");
        std::fs::create_dir(&fresh_dir).unwrap();
        assert!(publish_copy(&fresh_dir, &dest, true).is_err());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(stamp_path(&dest)).unwrap(), old_stamp);
        assert!(std::fs::metadata(&dest).unwrap().permissions().readonly());

        // 2) An actual `std::fs::rename` failure after preparing `dest` must
        // restore read-only and leave both the old file and its stamp intact.
        let fresh_file = downloaded(d.path(), "two", 2000);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            const FILE_SHARE_READ: u32 = 0x0000_0001;
            let _lock = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&dest)
                .unwrap();
            assert!(publish_copy(&fresh_file, &dest, true).is_err());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if unsafe { libc::geteuid() } != 0 {
                let prev_mode = std::fs::metadata(d.path()).unwrap().permissions().mode();
                std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
                let res = publish_copy(&fresh_file, &dest, true);
                std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(prev_mode)).unwrap();
                assert!(res.is_err());
            }
        }

        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(stamp_path(&dest)).unwrap(), old_stamp);
        assert!(std::fs::metadata(&dest).unwrap().permissions().readonly());
        assert!(!copy_edited(&dest), "failed publish must leave the old copy valid");
    }

    #[test]
    fn edited_cached_copies_are_kept() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("a~1.txt");
        publish_copy(&downloaded(d.path(), "one", 1000), &dest, true).unwrap();
        // The same size and a later time once passed for a fresh copy.
        edit(&dest, "two");
        assert!(copy_edited(&dest) && !usable_copy(&dest, &server_file(3, 1000)));
        // A thumbnail leaves the edits where they are.
        assert!(publish_copy(&downloaded(d.path(), "new", 2000), &dest, false).is_err());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "two");
        // Opening moves them out of the way of the new download.
        let kept = publish_copy(&downloaded(d.path(), "new", 2000), &dest, true).unwrap().unwrap();
        assert_eq!(kept, d.path().join("a~1.local-edits-1.txt"));
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "two");
        assert!(!std::fs::metadata(&kept).unwrap().permissions().readonly());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "new");
        // And again, without touching the first ones.
        edit(&dest, "three");
        let second = publish_copy(&downloaded(d.path(), "new", 2000), &dest, true).unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "three");
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "two");
        // Edits made before there were notes are known by their time.
        let old = d.path().join("b~1.txt");
        std::fs::write(&old, "mine").unwrap();
        set_time(&old, UNIX_EPOCH + Duration::from_millis(1_000_500));
        assert!(copy_edited(&old));
    }

    #[test]
    fn pruning_the_cache_spares_edited_copies() {
        let d = tempfile::tempdir().unwrap();
        let (root, week) = (d.path(), Duration::from_secs(7 * 24 * 3600));
        let sub = root.join("acc");
        std::fs::create_dir_all(root.join(".thumbs")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        let long_ago = SystemTime::now() - week * 3;
        let copy = |name: &str| {
            let dest = sub.join(name);
            publish_copy(&downloaded(&sub, "one", 1000), &dest, true).unwrap();
            set_time(&stamp_path(&dest), long_ago);
            dest
        };
        let (unused, edited, aside, recent) = (copy("u~1.txt"), copy("e~1.txt"), copy("k~1.txt"), copy("r~1.txt"));
        edit(&edited, "two");
        set_time(&edited, long_ago);
        edit(&aside, "three");
        let aside = set_aside(&aside).unwrap();
        // Whole seconds, as some file systems store it.
        set_time(&aside, UNIX_EPOCH + Duration::from_secs(5000));
        assert!(usable_copy(&recent, &server_file(3, 1000)), "used again");
        let thumb = root.join(".thumbs/t.jpg");
        std::fs::write(&thumb, "t").unwrap();
        set_time(&thumb, long_ago);

        prune_cache(root, week);
        assert!(!unused.exists() && !stamp_path(&unused).exists() && !thumb.exists());
        assert_eq!(std::fs::read_to_string(&edited).unwrap(), "two");
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), "three");
        assert!(recent.exists(), "opened a moment ago, though the file itself is old");
    }

    #[test]
    fn remote_folder_names_are_case_sensitive() {
        let entry = |name: &str, is_dir: bool| RemoteEntry {
            name: name.into(),
            rel_path: name.into(),
            is_dir,
            size: 0,
            modified_unix: None,
            remote_id: None,
            thumbnail_url: None,
            parent_id: None,
            media: None,
        };
        let names = folder_names([entry("Docs", true), entry("readme.txt", false)]);
        assert_eq!(folder_kind(&names, "Docs"), Some(true));
        assert_eq!(folder_kind(&names, "readme.txt"), Some(false));
        assert_eq!(folder_kind(&names, "docs"), None, "case-sensitive server names");
        assert_eq!(folder_kind(&names, "README.txt"), None);
        // Free-name lookup must not think `docs` collides with `Docs`.
        let taken = folder_names([entry("Docs", true)]);
        assert_eq!(unique_name(|n| taken.contains_key(n), "docs"), "docs");
        assert_eq!(unique_name(|n| taken.contains_key(n), "Docs"), "Docs (2)");
        let taken = folder_names([entry("A.txt", false)]);
        assert_eq!(unique_name(|n| taken.contains_key(n), "a.txt"), "a.txt");
    }

    #[test]
    fn pruning_removes_old_orphaned_stamps() {
        let d = tempfile::tempdir().unwrap();
        let (root, week) = (d.path(), Duration::from_secs(7 * 24 * 3600));
        let sub = root.join("acc");
        std::fs::create_dir_all(&sub).unwrap();
        let long_ago = SystemTime::now() - week * 3;
        // A stamp whose copy disappeared long ago.
        let orphan = stamp_path(&sub.join("gone~1.txt"));
        std::fs::write(&orphan, "1 100").unwrap();
        set_time(&orphan, long_ago);
        // A recent orphan is still kept until it is old too.
        let recent_orphan = stamp_path(&sub.join("recent~1.txt"));
        std::fs::write(&recent_orphan, "1 100").unwrap();
        // An edited copy keeps its (old) note.
        let edited = sub.join("edited~1.txt");
        publish_copy(&downloaded(&sub, "one", 1000), &edited, true).unwrap();
        edit(&edited, "two");
        let edited_stamp = stamp_path(&edited);
        set_time(&edited_stamp, long_ago);

        prune_cache(root, week);
        assert!(!orphan.exists(), "old orphaned stamp was not removed");
        assert!(recent_orphan.exists(), "recent stamp must stay");
        assert!(edited.exists(), "edited copy must stay");
        assert!(edited_stamp.exists(), "stamp of an existing copy must stay");
    }

    #[test]
    fn unique_names_skip_taken_ones() {
        let taken = ["a.txt", "a (2).txt", "dir"];
        let t = |n: &str| taken.contains(&n);
        assert_eq!(unique_name(t, "b.txt"), "b.txt");
        assert_eq!(unique_name(t, "a.txt"), "a (3).txt");
        assert_eq!(unique_name(t, "dir"), "dir (2)");
    }

    #[test]
    fn places_extend_by_name() {
        let r = Place::Remote { acc: "c".into(), rel: String::new() };
        assert_eq!(r.child("A"), Place::Remote { acc: "c".into(), rel: "A".into() });
        assert_eq!(r.child("A").child("b"), Place::Remote { acc: "c".into(), rel: "A/b".into() });
        assert_eq!(Place::Local(PathBuf::from("/x")).child("y"), Place::Local(PathBuf::from("/x/y")));
    }

    #[test]
    fn cloud_errors_read_clearly() {
        assert_eq!(describe_err("boom"), "boom");
        assert_eq!(describe_err(folderfox_cloud::CANCELLED), tr("отменено"));
        assert_eq!(describe_err(folderfox_cloud::UNSUPPORTED), tr("Облако не поддерживает это действие здесь"));
    }

    #[test]
    fn precheck_rules() {
        let c = make("c", "Docs");
        let local = PathBuf::from("/tmp/a");
        assert_eq!(precheck(FileOp::DeletePermanently, std::slice::from_ref(&c), None), Ok(true));
        assert!(precheck(FileOp::DeletePermanently, &[c.clone(), local.clone()], None).is_err());
        assert_eq!(precheck(FileOp::Copy, std::slice::from_ref(&local), Some(&c)), Ok(true));
        assert!(precheck(FileOp::Copy, std::slice::from_ref(&c), Some(&make("c", "Docs/Sub"))).is_err(), "into itself");
        assert_eq!(precheck(FileOp::Move, &[make("c", "Docs/a.txt")], Some(&c)), Ok(false), "same folder");
        assert!(precheck(FileOp::Copy, std::slice::from_ref(&local), Some(Path::new(crate::fs::HOME))).is_err());
        assert!(involves_cloud(&[local], &c) && !involves_cloud(&[PathBuf::from("/a")], Path::new("/b")));
    }

    fn remote(acc: &str, rel: &str) -> Place {
        Place::Remote { acc: acc.into(), rel: rel.into() }
    }

    #[test]
    fn places_are_compared_by_account_and_path() {
        assert!(place_inside(&remote("a", "Docs/Sub"), &remote("a", "Docs")));
        assert!(place_inside(&remote("a", "Docs"), &remote("a", "Docs")));
        assert!(!place_inside(&remote("a", "Docs2"), &remote("a", "Docs")), "a prefix of the text is not a parent");
        assert!(!place_inside(&remote("b", "Docs/Sub"), &remote("a", "Docs")), "another account");
        assert!(place_parent_is(&remote("a", "Docs/x.txt"), &remote("a", "Docs")));
        assert!(place_parent_is(&remote("a", "x.txt"), &remote("a", "")));
        assert!(!place_parent_is(&remote("a", "Docs/x.txt"), &remote("a", "Other")));
    }

    #[test]
    fn replacing_the_source_itself_is_recognised() {
        // One of several sources already lies in the destination: uploading it
        // "over" itself, then deleting the source, would lose the file.
        assert!(same_remote("a", "Docs/x.txt", "a", "Docs", "x.txt"));
        assert!(same_remote("a", "/Docs/x.txt/", "a", "Docs/", "x.txt"));
        assert!(same_remote("a", "x.txt", "a", "", "x.txt"));
        assert!(!same_remote("a", "Docs/X.TXT", "a", "Docs/", "x.txt"), "remote paths are case-sensitive");
        assert!(!same_remote("a", "Docs/a.txt", "a", "docs", "a.txt"));
        assert!(!same_remote("a", "Docs/x.txt", "b", "Docs", "x.txt"), "another account");
        assert!(!same_remote("a", "Docs/x.txt", "a", "Other", "x.txt"));
    }

    #[test]
    fn server_names_become_safe_local_names() {
        let fix = |n: &str, local: bool, win: bool| fix_name_for(n, local, win);
        for bad in ["", ".", "..", "a\0b"] {
            assert_eq!(fix(&bad.replace("\\0", "\0"), true, false), NameFix::Skip, "{bad:?}");
        }
        assert_eq!(fix("ok.txt", true, true), NameFix::Same);
        assert_eq!(fix("a/b", true, false), NameFix::Changed("a_b".into()));
        assert_eq!(fix("..\\evil", true, false), NameFix::Changed(".._evil".into()));
        assert_eq!(fix("C:\\x", true, true), NameFix::Changed("C__x".into()));
        assert_eq!(fix("file.txt:stream", true, true), NameFix::Changed("file.txt_stream".into()));
        assert_eq!(fix("a:b", true, false), NameFix::Same, "a colon is fine outside Windows");
        assert_eq!(fix("CON", true, true), NameFix::Changed("_CON".into()));
        assert_eq!(fix("com1.txt", true, true), NameFix::Changed("_com1.txt".into()));
        assert_eq!(fix("COM0", true, true), NameFix::Same);
        assert_eq!(fix("COM¹.txt", true, true), NameFix::Changed("_COM¹.txt".into()));
        assert_eq!(fix("lpt²", true, true), NameFix::Changed("_lpt²".into()));
        assert_eq!(fix("COM¹x", true, true), NameFix::Same);
        assert_eq!(fix("name. ", true, true), NameFix::Changed("name".into()));
        assert_eq!(fix("tab\there", true, false), NameFix::Changed("tab_here".into()));
        // For a server: control characters (FTP command injection) and backslashes go.
        assert_eq!(fix("a\r\nDELE x", false, false), NameFix::Changed("a__DELE x".into()));
        assert_eq!(fix("a:b?", false, true), NameFix::Same);
    }

    #[test]
    fn typed_names_are_validated() {
        for ok in ["a", "My folder", "файл.txt", "a:b"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", " ", ".", "..", "a/b", "a\\b", "x\ny", "x\0"] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn download_size_check() {
        assert!(size_matches(10, 10) && size_matches(5, 0));
        assert!(!size_matches(9, 10), "a short download is refused");
        let zero = RemoteEntry {
            name: "a.bin".into(),
            rel_path: "a.bin".into(),
            is_dir: false,
            size: 0,
            modified_unix: None,
            remote_id: None,
            media: None,
            parent_id: None,
            thumbnail_url: None,
        };
        assert!(verify_remote_entry_size(Some(&zero), "a.bin", 0).is_ok());
        assert!(
            verify_remote_entry_size(Some(&zero), "a.bin", 128).is_err(),
            "zero server size must not validate a non-empty move"
        );
        assert!(verify_remote_entry_size(None, "a.bin", 0).is_err());
    }

    #[test]
    fn missing_plugin_vfs_prefix_stays_isolated_from_cloud_profiles() {
        assert_eq!(canonical("plugin:nonexistent-vfs"), "plugin:nonexistent-vfs");
        assert!(account("plugin:nonexistent-vfs").is_none());
        assert!(profile("plugin:nonexistent-vfs").is_err());
    }

    #[test]
    fn clipboard_marker_ignores_a_later_copy_elsewhere() {
        let items = vec![make("c", "a.txt"), make("c", "b.txt")];
        clip_set(&items, true);
        assert!(clip_active());
        let marker = clip_marker(&items);
        assert_eq!(clip_take_if(Some(&marker)), Some((items.clone(), true)));
        assert!(clip_active(), "still valid until something else is copied");
        assert_eq!(clip_take_if(Some("something copied in another app")), None);
        assert!(!clip_active());
        clip_set(&items, false);
        assert_eq!(clip_take_if(None), None, "clipboard now holds files or nothing");
    }
}

#[cfg(test)]
mod thumb_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn thumbnail_download_size_limit() {
        assert!(!thumb_size_ok(0));
        assert!(thumb_size_ok(1));
        assert!(thumb_size_ok(THUMB_MAX_BYTES));
        assert!(!thumb_size_ok(THUMB_MAX_BYTES + 1));
    }

    #[test]
    fn gate_never_lets_more_than_the_limit_in() {
        use std::sync::atomic::AtomicUsize;
        static GATE: Gate = Gate::new(2);
        static NOW: AtomicUsize = AtomicUsize::new(0);
        static PEAK: AtomicUsize = AtomicUsize::new(0);
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    let _g = GATE.enter();
                    let n = NOW.fetch_add(1, Ordering::SeqCst) + 1;
                    PEAK.fetch_max(n, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    NOW.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert!(PEAK.load(Ordering::SeqCst) <= 2);
        assert_eq!(*GATE.inside.lock().unwrap(), 0);
    }
}
