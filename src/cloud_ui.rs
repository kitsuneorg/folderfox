//! Self-hosted Clouds (Nextcloud, WebDAV, Immich, Cloudreve) & FTP: the
//! account store (`clouds.json` + keychain) and the dialog that adds, edits,
//! tests and removes accounts. Browsing happens in the file pane (`cloud_vfs`).

use crate::design::{inline_error_banner, modal_footer, modal_header};
use crate::ui::{ButtonA11y as _, CenteredDialog as _, ResizableSpec};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use folderfox_cloud::{CloudKind, CloudProfile, CloudProfiles};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use std::collections::{HashMap, HashSet};

fn profiles_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("clouds.json"))
}

/// Secrets that could not be stored in the system keychain. They live only in
/// memory for the current session and are never written to `clouds.json`.
static SESSION_SECRETS: std::sync::Mutex<Option<HashMap<String, String>>> = std::sync::Mutex::new(None);

fn session_secret_set(id: &str, secret: &str) {
    let mut g = SESSION_SECRETS.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(HashMap::new).insert(id.to_string(), secret.to_string());
}

fn session_secret_get(id: &str) -> Option<String> {
    let g = SESSION_SECRETS.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().and_then(|m| m.get(id).cloned())
}

fn session_secret_clear(id: &str) {
    let mut g = SESSION_SECRETS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = g.as_mut() {
        m.remove(id);
    }
}

/// Protects one secret with the platform keychain. `Err` means it must not be
/// written to disk.
fn protect_for_disk(id: &str, secret: &str) -> Result<String, String> {
    if secret.is_empty() {
        return Ok(String::new());
    }
    #[cfg(windows)]
    {
        let _ = id;
        folderfox_win::vault::protect_secret(secret)
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux_vault::protect_secret(id, secret)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (id, secret);
        Err("no secret storage on this platform".to_string())
    }
}

struct LightCache {
    profiles: CloudProfiles,
    stamp: Option<(Option<SystemTime>, u64)>,
    checked_at: std::time::Instant,
}

static LIGHT_PROFILES_CACHE: std::sync::Mutex<Option<LightCache>> = std::sync::Mutex::new(None);
static LIGHT_CACHE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LIGHT_REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct ResetRefreshing;

impl Drop for ResetRefreshing {
    fn drop(&mut self) {
        LIGHT_REFRESHING.store(false, std::sync::atomic::Ordering::Release);
    }
}

fn file_stamp(path: &std::path::Path) -> Option<(Option<SystemTime>, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok(), m.len()))
}

pub fn invalidate_light_cache() {
    let mut g = LIGHT_PROFILES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    LIGHT_CACHE_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    *g = None;
}

fn commit_light_refresh(expected_gen: u64, profiles: CloudProfiles, stamp: Option<(Option<SystemTime>, u64)>) -> bool {
    let mut g = LIGHT_PROFILES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if LIGHT_CACHE_GEN.load(std::sync::atomic::Ordering::Acquire) != expected_gen {
        return false;
    }
    *g = Some(LightCache {
        profiles,
        stamp,
        checked_at: std::time::Instant::now(),
    });
    true
}

/// The accounts as stored, without decrypting any secret (cached in RAM;
/// invalidated on `mutate_profiles_blocking` and refreshed off the UI thread
/// when `clouds.json` is modified externally).
pub fn load_profiles_light() -> CloudProfiles {
    let mut g = LIGHT_PROFILES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = g.as_mut() {
        let out = cached.profiles.clone();
        if cached.checked_at.elapsed() >= std::time::Duration::from_secs(5)
            && !LIGHT_REFRESHING.swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            cached.checked_at = std::time::Instant::now();
            let prev_stamp = cached.stamp;
            let cache_gen = LIGHT_CACHE_GEN.load(std::sync::atomic::Ordering::Acquire);
            drop(g);
            let spawned = std::thread::Builder::new().name("clouds-cache-check".into()).spawn(move || {
                let _reset = ResetRefreshing;
                if let Some(f) = profiles_file() {
                    let cur_stamp = file_stamp(&f);
                    if cur_stamp != prev_stamp {
                        let reloaded = load_profiles_read_only(&f);
                        commit_light_refresh(cache_gen, reloaded, cur_stamp);
                    }
                }
            });
            if spawned.is_err() {
                LIGHT_REFRESHING.store(false, std::sync::atomic::Ordering::Release);
            }
        }
        return out;
    }
    let file = profiles_file();
    let stamp = file.as_deref().and_then(file_stamp);
    let loaded = file.map(|f| load_profiles_read_only(&f)).unwrap_or_default();
    *g = Some(LightCache {
        profiles: loaded.clone(),
        stamp,
        checked_at: std::time::Instant::now(),
    });
    loaded
}

/// Profiles whose stored secret could not be read from the keychain (their
/// `secret` is empty and must not be mistaken for "no password").
static LOCKED: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);

pub fn is_locked(id: &str) -> bool {
    LOCKED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.contains(id))
}

fn set_locked(id: &str, locked: bool) {
    let mut g = LOCKED.lock().unwrap_or_else(|e| e.into_inner());
    let set = g.get_or_insert_with(Default::default);
    if locked {
        set.insert(id.to_string());
    } else {
        set.remove(id);
    }
}

/// Applies in-memory session secrets over loaded profiles. Session secrets are
/// only populated when the system keychain rejected a save (and cleared once a
/// later save succeeds or the account is removed), so they always win over a
/// stale or locked keychain entry for the rest of this session.
fn apply_session_secrets(profiles: &mut CloudProfiles) {
    for p in &mut profiles.profiles {
        if let Some(s) = session_secret_get(&p.id) {
            p.secret = s;
            set_locked(&p.id, false);
        }
    }
}

/// Loads both decrypted profiles and the exact raw on-disk snapshot (plus
/// in-process secret generations) for optimistic conflict detection in `CloudModal`.
fn load_profiles_snapshot() -> (CloudProfiles, CloudProfiles, std::collections::HashMap<String, u64>) {
    let raw = profiles_file().map(|f| load_profiles_read_only(&f)).unwrap_or_default();
    let gens = snapshot_secret_gens();
    let full = unlock_profiles(raw.clone());
    (full, raw, gens)
}

pub fn load_profiles() -> CloudProfiles {
    let raw = profiles_file().map(|f| load_profiles_read_only(&f)).unwrap_or_default();
    unlock_profiles(raw)
}

fn unlock_profiles(mut profiles: CloudProfiles) -> CloudProfiles {
    // A secret that cannot be unlocked stays empty: the stored blob or
    // reference must never be sent to a server as a password.
    #[cfg(windows)]
    for p in &mut profiles.profiles {
        match folderfox_win::vault::unprotect_secret(&p.secret) {
            Ok(plain) => {
                p.secret = plain;
                set_locked(&p.id, false);
            }
            Err(_) => {
                p.secret.clear();
                set_locked(&p.id, true);
            }
        }
    }
    #[cfg(target_os = "linux")]
    for p in &mut profiles.profiles {
        match crate::linux_vault::unprotect_secret(&p.id, &p.secret) {
            Ok(plain) => {
                p.secret = plain;
                set_locked(&p.id, false);
            }
            Err(_) => {
                p.secret.clear();
                set_locked(&p.id, true);
            }
        }
    }
    apply_session_secrets(&mut profiles);
    profiles
}

/// What to do with the secret of one account when `clouds.json` is written.
#[derive(Debug, PartialEq, Eq)]
enum SecretOnDisk {
    /// The keychain took it: write this token.
    Token(String),
    /// Write again what the file already holds for an unchanged or locked secret.
    Keep(String),
    /// Leave the disk field empty without clearing any in-memory session secret.
    KeepEmpty,
    /// The user changed the password, but the keychain rejected it: keep the
    /// old disk reference, hold the new secret in memory for this session, and
    /// warn the user.
    KeepSessionFallback(String),
    /// Nothing can be written: the secret lasts until the program is closed.
    SessionOnly,
}

/// `stored` is what `clouds.json` holds for the account now. It is dropped only
/// for a new token, never because the keychain did not answer: the password is
/// still in there, and without the reference it could not be found again.
fn secret_on_disk(
    secret: &str,
    stored: Option<&str>,
    password_changed: bool,
    protect: impl FnOnce(&str) -> Result<String, String>,
) -> SecretOnDisk {
    let stored = stored.filter(|s| !s.is_empty());
    // No password in memory or left blank in an edit: keep whatever is on disk
    // without clearing any session-only fallback secret.
    if secret.is_empty() {
        return stored.map_or(SecretOnDisk::KeepEmpty, |s| SecretOnDisk::Keep(s.to_string()));
    }
    // Password was not changed in this edit and a stored reference already
    // exists on disk: keep it without calling `protect`, so a stale window
    // snapshot never overwrites a password updated elsewhere.
    if !password_changed
        && let Some(s) = stored
    {
        return SecretOnDisk::Keep(s.to_string());
    }
    match (protect(secret), stored) {
        (Ok(token), _) => SecretOnDisk::Token(token),
        (Err(_), Some(s)) if password_changed => SecretOnDisk::KeepSessionFallback(s.to_string()),
        (Err(_), Some(s)) => SecretOnDisk::Keep(s.to_string()),
        (Err(_), None) => SecretOnDisk::SessionOnly,
    }
}

enum SessionUpdate {
    Set(String),
    /// Only populate when no newer session fallback secret is already stored,
    /// so a stale window never overwrites a password changed elsewhere.
    SetIfAbsent(String),
    Clear,
}

fn apply_session_updates(session_updates: Vec<(String, SessionUpdate)>) {
    for (id, update) in session_updates {
        match update {
            SessionUpdate::Set(s) => {
                session_secret_set(&id, &s);
                set_locked(&id, false);
            }
            SessionUpdate::SetIfAbsent(s) => {
                if session_secret_get(&id).is_none() {
                    session_secret_set(&id, &s);
                }
                set_locked(&id, false);
            }
            SessionUpdate::Clear => {
                session_secret_clear(&id);
                set_locked(&id, false);
            }
        }
    }
}

/// Picks what to write to disk and which secrets to keep in memory for each
/// profile, calling `protect` for every secret that must be stored in the
/// system keychain. Pure apart from `protect`, so it can be tested with a
/// failing keychain.
fn plan_profile_secrets(
    to_save: &mut CloudProfiles,
    stored: &CloudProfiles,
    changed_secret_ids: &HashSet<String>,
    mut protect: impl FnMut(&str, &str) -> Result<String, String>,
) -> (Vec<(String, SessionUpdate)>, Vec<String>) {
    let mut unsaved = Vec::new();
    let mut session_updates: Vec<(String, SessionUpdate)> = Vec::new();
    for prof in &mut to_save.profiles {
        let old = stored.find(&prof.id).map(|o| o.secret.as_str());
        let changed = changed_secret_ids.contains(&prof.id);
        match secret_on_disk(&prof.secret, old, changed, |secret| protect(&prof.id, secret)) {
            SecretOnDisk::Token(token) => {
                session_updates.push((prof.id.clone(), SessionUpdate::Clear));
                prof.secret = token;
            }
            SecretOnDisk::Keep(old) => {
                if !prof.secret.is_empty() {
                    session_updates.push((prof.id.clone(), SessionUpdate::SetIfAbsent(prof.secret.clone())));
                }
                prof.secret = old;
            }
            SecretOnDisk::KeepEmpty => {
                prof.secret.clear();
            }
            SecretOnDisk::KeepSessionFallback(old) => {
                session_updates.push((prof.id.clone(), SessionUpdate::Set(prof.secret.clone())));
                prof.secret = old;
                unsaved.push(prof.name.clone());
            }
            SecretOnDisk::SessionOnly => {
                session_updates.push((prof.id.clone(), SessionUpdate::Set(prof.secret.clone())));
                prof.secret = String::new();
                unsaved.push(prof.name.clone());
            }
        }
    }
    (session_updates, unsaved)
}

enum ProfileUpdate {
    Insert(CloudProfile),
    Update {
        profile: CloudProfile,
        /// Exact raw on-disk profile snapshot captured when this window loaded
        /// `clouds.json`; required so an edit can never proceed without a baseline.
        expected_disk: CloudProfile,
        /// In-process secret generation for this profile when the window loaded
        /// (detects Linux libsecret rotations where `secret-tool:<id>` is unchanged).
        expected_secret_gen: u64,
    },
    Remove(String),
}

struct ProfileMutation {
    saved_id: Option<String>,
    unsaved: Vec<String>,
    removed: Option<CloudProfile>,
}

/// Serializes read-modify-write cycles on `clouds.json` across windows.
static CLOUDS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Monotonic per-profile generation bumped whenever a password/secret is
/// explicitly replaced, so concurrent windows detect Linux keychain rotations
/// whose `secret-tool:<id>` disk token string does not change.
static SECRET_GENS: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> =
    std::sync::Mutex::new(None);

fn secret_gen_of(id: &str) -> u64 {
    SECRET_GENS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(id).copied())
        .unwrap_or(0)
}

fn bump_secret_gen(id: &str) {
    let mut g = SECRET_GENS.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(std::collections::HashMap::new);
    let entry = map.entry(id.to_string()).or_insert(0);
    *entry = entry.wrapping_add(1);
}

fn snapshot_secret_gens() -> std::collections::HashMap<String, u64> {
    SECRET_GENS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

/// Strict loader for read-modify-write mutations: treats a missing file as
/// empty, but propagates read/parse errors so a corrupt `clouds.json` is never
/// silently wiped or reported as a successful removal.
fn load_profiles_strict(file: &std::path::Path) -> Result<CloudProfiles, String> {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(CloudProfiles::default()),
        Err(e) => return Err(e.to_string()),
    };
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// Read-only loader for UI/cache callers: never renames or quarantines a
/// corrupt `clouds.json`, so [`load_profiles_strict`] still fails closed on
/// subsequent writes instead of mistaking a quarantined file for an empty list.
fn load_profiles_read_only(file: &std::path::Path) -> CloudProfiles {
    match load_profiles_strict(file) {
        Ok(p) => p,
        Err(e) => {
            crate::debug_log!("clouds.json read failed (left untouched on disk): {e}");
            CloudProfiles::default()
        }
    }
}

fn ensure_unique_id(profiles: &CloudProfiles, desired: &str) -> String {
    if profiles.find(desired).is_none() {
        return desired.to_string();
    }
    for n in 1u64.. {
        let candidate = format!("{desired}-{n}");
        if profiles.find(&candidate).is_none() {
            return candidate;
        }
    }
    unreachable!()
}

/// Applies one change to the freshest `clouds.json`: reloads the file under
/// [`CLOUDS_LOCK`], changes only the one profile, and writes it back
/// atomically. Other profiles saved by another window are kept as they are.
/// Secrets of the changed profile go through [`plan_profile_secrets`]; when
/// the keychain fails, the stored reference is kept and the new secret lives
/// only in memory for this session. Returns the final persisted id and the
/// names of profiles whose secret was not saved.
fn mutate_profiles_in(
    file: &std::path::Path,
    update: ProfileUpdate,
    changed_secret_ids: &HashSet<String>,
    protect: impl FnMut(&str, &str) -> Result<String, String>,
) -> Result<ProfileMutation, String> {
    let _guard = CLOUDS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let stored = load_profiles_strict(file)?;
    let mut profiles = stored.clone();
    let mut removed = None;
    let mut saved_id = None;
    let mut session_updates = Vec::new();
    let mut unsaved = Vec::new();
    let mut changed = true;
    let mut effective_changed = changed_secret_ids.clone();
    let profile_to_save = match update {
        ProfileUpdate::Insert(mut profile) => {
            let unique_id = ensure_unique_id(&stored, &profile.id);
            if unique_id != profile.id {
                if effective_changed.remove(&profile.id) {
                    effective_changed.insert(unique_id.clone());
                }
                profile.id = unique_id;
            }
            saved_id = Some(profile.id.clone());
            Some(profile)
        }
        ProfileUpdate::Update { profile, expected_disk, expected_secret_gen } => {
            let Some(current) = stored.find(&profile.id) else {
                return Err(trf("Облако «{}» не найдено", &[&profile.id]));
            };
            if &expected_disk != current || expected_secret_gen != secret_gen_of(&profile.id) {
                return Err(tr("Профиль был изменён в другом окне. Обновите данные и сохраните снова.").to_string());
            }
            saved_id = Some(profile.id.clone());
            Some(profile)
        }
        ProfileUpdate::Remove(id) => {
            removed = profiles.find(&id).cloned();
            changed = profiles.remove(&id);
            None
        }
    };
    let mut secret_changed_id = None;
    if let Some(profile) = profile_to_save {
        let id = profile.id.clone();
        if effective_changed.contains(&id) {
            secret_changed_id = Some(id.clone());
        }
        let old = stored.find(&id).cloned();
        let mut single = CloudProfiles { profiles: vec![profile] };
        let old_set = CloudProfiles { profiles: old.into_iter().collect() };
        let (updates, names) = plan_profile_secrets(&mut single, &old_set, &effective_changed, protect);
        // `protect` may already have mutated the system keychain (e.g. Linux
        // `secret-tool`) even if the subsequent `clouds.json` write fails;
        // bump the generation now so other windows never miss the rotation.
        if let Some(ref cid) = secret_changed_id
            && names.is_empty()
        {
            bump_secret_gen(cid);
        }
        session_updates = updates;
        unsaved = names;
        let saved = single.profiles.remove(0);
        profiles.upsert(saved);
    }
    if !changed {
        return Ok(ProfileMutation { saved_id, unsaved, removed });
    }
    let written = crate::util::write_json_atomic(file, &profiles, true).map_err(|e| e.to_string());
    // Apply in-memory session updates only after `clouds.json` is written.
    if written.is_ok() {
        apply_session_updates(session_updates);
        if let Some(id) = secret_changed_id
            && !unsaved.is_empty()
        {
            bump_secret_gen(&id);
        }
    }
    invalidate_light_cache();
    crate::cloud_vfs::invalidate_accounts();
    written.map(|()| ProfileMutation { saved_id, unsaved, removed })
}

fn mutate_profiles_blocking(
    update: ProfileUpdate,
    changed_secret_ids: &HashSet<String>,
) -> Result<ProfileMutation, String> {
    let file = profiles_file().ok_or_else(|| tr("нет папки настроек").to_string())?;
    mutate_profiles_in(&file, update, changed_secret_ids, protect_for_disk)
}

fn save_profile_blocking(
    profile: &CloudProfile,
    edit_baseline: Option<(CloudProfile, u64)>,
    changed_secret_ids: &HashSet<String>,
) -> Result<ProfileMutation, String> {
    let update = match edit_baseline {
        None => ProfileUpdate::Insert(profile.clone()),
        Some((expected_disk, expected_secret_gen)) => ProfileUpdate::Update {
            profile: profile.clone(),
            expected_disk,
            expected_secret_gen,
        },
    };
    mutate_profiles_blocking(update, changed_secret_ids)
}

/// Asks before an account is forgotten together with its password.
pub fn ask_remove(name: &str, window: &mut Window, cx: &mut App, go: impl Fn(&mut Window, &mut App) + 'static) {
    let (go, text) = (Rc::new(go), trf("Аккаунт «{}» и сохранённый пароль будут удалены. Файлы в облаке останутся.", &[&name]));
    window.open_centered(cx, move |dialog, _, cx| {
        let go = go.clone();
        dialog
            .title(tr("Отключить облако?"))
            .w(crate::ui::s(460.))
            .child(div().child(text.clone()))
            .footer(
                modal_footer(cx).child(div().flex_1()).child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("cloud-ask-no")
                                .label(tr("Отмена"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cloud-ask-yes")
                                .primary()
                                .label(tr("Отключить"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    go(window, cx);
                                }),
                        ),
                ),
            )
    });
}

/// The original profile plus, for an SFTP profile whose endpoint is a
/// `~/.ssh/config` alias, the resolved profile whose pool entries must also be
/// evicted.
fn evict_targets_for_sftp(p: &CloudProfile, hosts: &[crate::sshconfig::SshHost]) -> Vec<CloudProfile> {
    let mut out = vec![p.clone()];
    if p.kind == CloudKind::Sftp
        && let Ok(resolved) = crate::cloud_vfs::apply_ssh_alias(p.clone(), hosts)
        && (resolved.endpoint != p.endpoint || resolved.username != p.username)
    {
        out.push(resolved);
    }
    out
}

fn evict_profile_credentials(p: &CloudProfile) {
    folderfox_cloud::evict_account(p);
    if p.kind == CloudKind::Sftp {
        for target in evict_targets_for_sftp(p, &crate::sshconfig::hosts()).into_iter().skip(1) {
            folderfox_cloud::evict_account(&target);
        }
    }
}

/// Removes a saved cloud/FTP profile and its stored secret. Blocks (keychain +
/// disk); call from a background worker.
fn remove_profile_blocking(id: &str) -> Result<(), String> {
    let mutation = mutate_profiles_blocking(ProfileUpdate::Remove(id.to_string()), &HashSet::new())?;
    if let Some(old) = mutation.removed {
        // The list goes first: the keychain entry is dropped only once the
        // account is really gone from the file.
        evict_profile_credentials(&old);
        #[cfg(target_os = "linux")]
        crate::linux_vault::clear_secret(id);
        session_secret_clear(id);
    }
    Ok(())
}

/// Removes the account after a question; a failure is told in `window`.
pub fn remove_asking(id: String, name: &str, window: &mut Window, cx: &mut App) {
    ask_remove(name, window, cx, move |window, cx| {
        let id = id.clone();
        window
            .spawn(cx, async move |cx| {
                let result = cx.background_executor().spawn(async move { remove_profile_blocking(&id) }).await;
                match result {
                    Ok(()) => {
                        let _ = cx.update(|_, cx| cx.refresh_windows());
                    }
                    Err(e) => {
                        let msg = trf("Не удалось сохранить список облаков: {}", &[&crate::i18n::say(&e)]);
                        let _ = cx.update(|window, cx| window.push_notification(msg, cx));
                    }
                }
            })
            .detach();
    });
}

/// Called with the start of an account to show it in the file pane.
pub type OpenAccount = Rc<dyn Fn(PathBuf, &mut Window, &mut App)>;

/// The "add / remove accounts" dialog. Clicking an account closes it and
/// calls `on_open` with the account's `cloud://` location.
pub fn open(on_open: OpenAccount, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| CloudModal::new(on_open, window, cx));
    window.open_resizable_centered(cx, ResizableSpec::design(700., 560., 520., 360.), move |dialog, _, cx| {
        dialog
            .title(modal_header(
                Lucide::Cloud,
                tr("Облака и серверы"),
                Some(tr("Подключённые облака и сетевые папки.").into()),
                cx,
            ))
            .child(view.clone())
            .footer(
                modal_footer(cx).child(div().flex_1()).child(
                    Button::new("cclose")
                        .small()
                        .label(tr("Закрыть"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    });
}

struct CloudModal {
    on_open: OpenAccount,
    profiles: CloudProfiles,
    /// Exact raw on-disk snapshot from the last load/save, used for optimistic
    /// conflict detection when saving an edit.
    disk_profiles: CloudProfiles,
    /// In-process secret generations at the time of the last load/save.
    secret_gens: std::collections::HashMap<String, u64>,
    /// Full profiles (with secrets) are still loading in the background.
    loaded: bool,
    /// A save is running in the background.
    saving: bool,
    /// The saved profile being edited in the form, if any.
    editing_id: Option<String>,
    /// Disk snapshot and secret generation captured when `start_edit` populated
    /// the form. Never silently fast-forwarded on conflict or unrelated
    /// disconnects, so retrying Save with stale form fields cannot bypass
    /// conflict detection.
    edit_baseline: Option<(CloudProfile, u64)>,
    /// A connection test is running in the background.
    testing: bool,
    /// Generation of the running test; stale results are discarded.
    test_gen: u64,
    test_status: Option<Result<String, String>>,
    error: Option<String>,
    new_kind: CloudKind,
    new_insecure_tls: bool,
    name_in: Entity<InputState>,
    url_in: Entity<InputState>,
    user_in: Entity<InputState>,
    secret_in: Entity<InputState>,
    key_in: Entity<InputState>,
    ssh_hosts: Vec<crate::sshconfig::SshHost>,
    _subs: Vec<Subscription>,
}

fn url_placeholder(kind: CloudKind) -> &'static str {
    match kind {
        CloudKind::Nextcloud => "https://cloud.example.com/remote.php/dav/files/user",
        CloudKind::WebDav => "https://dav.example.com/files",
        CloudKind::Immich => "https://immich.example.com",
        CloudKind::Cloudreve => "https://drive.example.com",
        CloudKind::Sftp => "host:22 / ssh-alias",
        CloudKind::S3 => "https://s3.example.com/bucket",
        CloudKind::Ftp => "ftps://host:21",
    }
}

/// Updates the profile `id` in place with `updated`, keeping its `id`. With
/// `keep_secret_if_empty`, an empty `updated.secret` keeps the saved secret.
/// Returns `false` without changing anything when `id` is unknown.
fn apply_edit_profile(profiles: &mut CloudProfiles, id: &str, updated: CloudProfile, keep_secret_if_empty: bool) -> bool {
    let Some(slot) = profiles.profiles.iter_mut().find(|p| p.id == id) else {
        return false;
    };
    let mut next = updated;
    next.id = id.to_string();
    if keep_secret_if_empty && next.secret.is_empty() {
        next.secret = slot.secret.clone();
    }
    *slot = next;
    true
}

/// Path listed to probe connectivity and authentication for `kind`.
/// Immich returns four static virtual folders for `""` without hitting the
/// network, so `"Albums"` is used to perform a real authenticated request.
fn test_probe_path(kind: CloudKind) -> &'static str {
    match kind {
        CloudKind::Immich => "Albums",
        _ => "",
    }
}

/// Connects to `profile` and lists its probe path. Blocks; call off the UI thread.
fn test_profile_blocking(profile: &CloudProfile) -> Result<(), String> {
    let profile = crate::cloud_vfs::usable(profile.clone())?;
    folderfox_cloud::list(&profile, test_probe_path(profile.kind)).map(|_| ())
}

impl CloudModal {
    fn new(on_open: OpenAccount, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name_in = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название (напр. Мой Immich)")));
        let url_in = cx.new(|cx| InputState::new(window, cx).placeholder(url_placeholder(CloudKind::Nextcloud)));
        let user_in = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Логин или email")));
        let secret_in = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Пароль / API-ключ")).masked(true));
        let key_in = cx.new(|cx| InputState::new(window, cx).placeholder(tr("SFTP: файл приватного ключа (необязательно)")));
        let mut subs = Vec::with_capacity(5);
        for input in [&name_in, &url_in, &user_in, &secret_in, &key_in] {
            subs.push(cx.subscribe(input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) && (this.testing || this.test_status.is_some()) {
                    this.invalidate_test();
                    cx.notify();
                }
            }));
        }
        // Show the account list immediately, then unlock secrets off the UI thread.
        let light = load_profiles_light();
        cx.spawn(async move |this, cx| {
            let (full, raw, gens) = cx.background_executor().spawn(async { load_profiles_snapshot() }).await;
            let _ = this.update(cx, |this, cx| {
                if !this.loaded {
                    this.profiles = full;
                    this.disk_profiles = raw;
                    this.secret_gens = gens;
                    this.loaded = true;
                    cx.notify();
                }
            });
        })
        .detach();
        Self {
            on_open,
            profiles: light.clone(),
            disk_profiles: light,
            secret_gens: std::collections::HashMap::new(),
            loaded: false,
            saving: false,
            editing_id: None,
            edit_baseline: None,
            testing: false,
            test_gen: 0,
            test_status: None,
            error: None,
            new_kind: CloudKind::Nextcloud,
            new_insecure_tls: false,
            name_in,
            url_in,
            user_in,
            secret_in,
            key_in,
            ssh_hosts: crate::sshconfig::hosts().into_iter().take(24).collect(),
            _subs: subs,
        }
    }

    fn effective_kind(&self, cx: &App) -> CloudKind {
        let ftp_enabled = crate::settings::General::get(cx).ui.feat_ftp;
        if !ftp_enabled && self.new_kind == CloudKind::Ftp && self.editing_id.is_none() {
            CloudKind::Nextcloud
        } else {
            self.new_kind
        }
    }

    fn form_profile(&self, id: String, existing: Option<&CloudProfile>, cx: &App) -> Result<CloudProfile, String> {
        let kind = self.effective_kind(cx);
        let name = self.name_in.read(cx).value().trim().to_string();
        let endpoint = self.url_in.read(cx).value().trim().to_string();
        if name.is_empty() || endpoint.is_empty() {
            return Err(tr("Укажите название и URL сервера.").to_string());
        }
        let mut secret = self.secret_in.read(cx).value().trim().to_string();
        if secret.is_empty()
            && let Some(old) = existing
        {
            secret = old.secret.clone();
        }
        Ok(CloudProfile {
            id,
            name,
            kind,
            endpoint,
            username: self.user_in.read(cx).value().trim().to_string(),
            secret,
            root_path: existing.map(|p| p.root_path.clone()).unwrap_or_default(),
            insecure_tls: kind == CloudKind::Immich && self.new_insecure_tls,
            key_file: if kind == CloudKind::Sftp {
                self.key_in.read(cx).value().trim().to_string()
            } else {
                String::new()
            },
            jumps: if kind == CloudKind::Sftp {
                existing.map(|p| p.jumps.clone()).unwrap_or_default()
            } else {
                Vec::new()
            },
        })
    }

    fn clear_fields(&mut self, window: &mut Window, cx: &mut Context<Self>, reset_kind: bool) {
        self.name_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.url_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.user_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.secret_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.key_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.secret_in.update(cx, |i, cx| i.set_placeholder(tr("Пароль / API-ключ"), window, cx));
        self.new_insecure_tls = false;
        if reset_kind {
            self.new_kind = CloudKind::Nextcloud;
            self.url_in.update(cx, |i, cx| i.set_placeholder(url_placeholder(CloudKind::Nextcloud), window, cx));
        }
    }

    fn invalidate_test(&mut self) {
        self.test_gen = self.test_gen.wrapping_add(1);
        self.testing = false;
        self.test_status = None;
    }

    fn start_edit(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.profiles.find(id).cloned() else { return };
        self.editing_id = Some(id.to_string());
        self.edit_baseline = self
            .disk_profiles
            .find(id)
            .cloned()
            .map(|disk| (disk, self.secret_gens.get(id).copied().unwrap_or(0)));
        self.new_kind = p.kind;
        self.new_insecure_tls = p.insecure_tls;
        self.name_in.update(cx, |i, cx| i.set_value(p.name.clone(), window, cx));
        self.url_in.update(cx, |i, cx| {
            i.set_value(p.endpoint.clone(), window, cx);
            i.set_placeholder(url_placeholder(p.kind), window, cx);
        });
        self.user_in.update(cx, |i, cx| i.set_value(p.username.clone(), window, cx));
        self.secret_in.update(cx, |i, cx| {
            i.set_value("", window, cx);
            i.set_placeholder(tr("Оставьте пустым, чтобы не менять"), window, cx);
        });
        self.key_in.update(cx, |i, cx| i.set_value(p.key_file.clone(), window, cx));
        self.error = None;
        self.invalidate_test();
        cx.notify();
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_id = None;
        self.edit_baseline = None;
        self.clear_fields(window, cx, true);
        self.error = None;
        self.invalidate_test();
        cx.notify();
    }

    fn save_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.loaded || self.saving {
            return;
        }
        let password_changed = !self.secret_in.read(cx).value().trim().is_empty();
        let (profile, editing, old_profile) = if let Some(edit_id) = self.editing_id.clone() {
            let Some(existing) = self.profiles.find(&edit_id).cloned() else {
                self.error = Some(trf("Облако «{}» не найдено", &[&edit_id]));
                cx.notify();
                return;
            };
            match self.form_profile(edit_id.clone(), Some(&existing), cx) {
                Ok(p) => (p, Some(edit_id), Some(existing)),
                Err(e) => {
                    self.error = Some(e);
                    cx.notify();
                    return;
                }
            }
        } else {
            static NEW_ID_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let seq = NEW_ID_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let id = format!("cloud-{ts}-{seq}");
            match self.form_profile(id, None, cx) {
                Ok(p) => (p, None, None),
                Err(e) => {
                    self.error = Some(e);
                    cx.notify();
                    return;
                }
            }
        };
        let edited_id = profile.id.clone();
        let was_edit = editing.is_some();
        let edit_baseline = if was_edit {
            let Some(baseline) = self.edit_baseline.clone() else {
                self.error = Some(tr("Профиль был изменён в другом окне. Обновите данные и сохраните снова.").to_string());
                cx.notify();
                return;
            };
            Some(baseline)
        } else {
            None
        };
        let mut saved_profile = profile.clone();
        if was_edit && !password_changed {
            // Do not send this window's stale decrypted secret back to disk or
            // session fallback; keep whatever another window most recently saved.
            saved_profile.secret.clear();
        }
        let mut changed_secrets = HashSet::new();
        if password_changed {
            changed_secrets.insert(edited_id.clone());
        }
        let previous = self.profiles.clone();
        if was_edit {
            if !apply_edit_profile(&mut self.profiles, &edited_id, profile, true) {
                self.error = Some(trf("Облако «{}» не найдено", &[&edited_id]));
                cx.notify();
                return;
            }
        } else {
            self.profiles.upsert(profile);
        }
        self.error = None;
        self.saving = true;
        self.invalidate_test();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let saved = save_profile_blocking(&saved_profile, edit_baseline, &changed_secrets);
                    if let Ok(ref mutation) = saved
                        && was_edit
                    {
                        if let Some(old) = old_profile {
                            evict_profile_credentials(&old);
                        }
                        if let Some(ref real_id) = mutation.saved_id {
                            crate::cloud_vfs::mark_dirty_accounts(std::slice::from_ref(real_id));
                        }
                    }
                    let snapshot = load_profiles_snapshot();
                    (saved, snapshot)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                let (saved, (fresh_full, fresh_raw, fresh_gens)) = result;
                match saved {
                    Ok(mutation) => {
                        this.profiles = fresh_full;
                        this.disk_profiles = fresh_raw;
                        this.secret_gens = fresh_gens;
                        if !mutation.unsaved.is_empty() {
                            window.push_notification(
                                tr("Пароль/ключ не сохранён: системное хранилище секретов недоступно. Он действует только до закрытия FolderFox."),
                                cx,
                            );
                        }
                        this.editing_id = None;
                        this.edit_baseline = None;
                        this.error = None;
                        this.clear_fields(window, cx, false);
                        this.invalidate_test();
                        cx.refresh_windows();
                    }
                    Err(e) => {
                        if fresh_raw.profiles.is_empty() && !previous.profiles.is_empty() {
                            this.profiles = previous;
                        } else {
                            this.profiles = fresh_full;
                            this.disk_profiles = fresh_raw;
                            this.secret_gens = fresh_gens;
                        }
                        this.error = Some(trf(
                            "Не удалось сохранить список облаков: {}",
                            &[&crate::i18n::say(&e)],
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn test_connection(&mut self, cx: &mut Context<Self>) {
        if self.saving || self.testing {
            return;
        }
        let candidate = if let Some(edit_id) = self.editing_id.clone() {
            let Some(existing) = self.profiles.find(&edit_id).cloned() else {
                self.error = Some(trf("Облако «{}» не найдено", &[&edit_id]));
                self.test_status = None;
                cx.notify();
                return;
            };
            match self.form_profile(edit_id, Some(&existing), cx) {
                Ok(p) => p,
                Err(e) => {
                    self.error = Some(e);
                    self.test_status = None;
                    cx.notify();
                    return;
                }
            }
        } else {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            match self.form_profile(format!("cloud-test-{ts}"), None, cx) {
                Ok(p) => p,
                Err(e) => {
                    self.error = Some(e);
                    self.test_status = None;
                    cx.notify();
                    return;
                }
            }
        };
        self.error = None;
        self.test_gen = self.test_gen.wrapping_add(1);
        let token = self.test_gen;
        self.testing = true;
        self.test_status = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { test_profile_blocking(&candidate) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.test_gen != token {
                    return;
                }
                this.testing = false;
                this.test_status = Some(match result {
                    Ok(()) => Ok(tr("Подключение успешно").to_string()),
                    Err(e) => Err(crate::i18n::say(&e)),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn disconnect(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.loaded || self.saving {
            return;
        }
        if self.editing_id.as_deref() == Some(id) {
            self.cancel_edit(window, cx);
        }
        let previous = self.profiles.clone();
        if self.profiles.remove(id) {
            let id = id.to_string();
            self.saving = true;
            cx.notify();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let res = remove_profile_blocking(&id);
                        let snapshot = load_profiles_snapshot();
                        (res, snapshot)
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.saving = false;
                    let (res, (fresh_full, fresh_raw, fresh_gens)) = result;
                    match res {
                        Ok(()) => {
                            this.profiles = fresh_full;
                            this.disk_profiles = fresh_raw;
                            this.secret_gens = fresh_gens;
                        }
                        Err(e) => {
                            this.profiles = previous;
                            this.error = Some(trf(
                                "Не удалось сохранить список облаков: {}",
                                &[&crate::i18n::say(&e)],
                            ));
                        }
                    }
                    cx.refresh_windows();
                    cx.notify();
                });
            })
            .detach();
        }
    }
}

impl Render for CloudModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, secondary, danger, success, primary) = (
            theme.muted_foreground,
            theme.border,
            theme.secondary,
            theme.danger,
            theme.success,
            theme.primary,
        );

        let ftp_enabled = crate::settings::General::get(cx).ui.feat_ftp;
        let active_kind = self.effective_kind(cx);
        let mut kinds = vec![CloudKind::Nextcloud, CloudKind::Immich, CloudKind::Cloudreve, CloudKind::WebDav];
        if ftp_enabled || active_kind == CloudKind::Ftp {
            kinds.push(CloudKind::Ftp);
        }
        kinds.extend([CloudKind::Sftp, CloudKind::S3]);
        let mut kind_row = h_flex().gap_1().flex_wrap();
        for (i, kind) in kinds.into_iter().enumerate() {
            kind_row = kind_row.child(
                Button::new(("ckind", i))
                    .small()
                    .label(kind.label())
                    .selected(active_kind == kind)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.new_kind = kind;
                        this.invalidate_test();
                        this.url_in.update(cx, |i, cx| i.set_placeholder(url_placeholder(kind), window, cx));
                        cx.notify();
                    })),
            );
        }

        let kind_hint = match active_kind {
            CloudKind::Immich => tr("Immich: URL (https://imm.example.com) + API-ключ (логин пусто) ИЛИ Email + Пароль."),
            CloudKind::Cloudreve => tr("Cloudreve v4: URL сервера + Email и пароль аккаунта (или токен доступа без логина). Для v3 и WebDAV: URL/dav + логин и пароль WebDAV."),
            CloudKind::Sftp => tr("SFTP: сервер (host, host:порт или алиас из ~/.ssh/config) и логин; пароль ИЛИ файл ключа (тогда пароль — это фраза ключа). Без них используются ssh-agent и ключи из ~/.ssh. Ключ сервера проверяется по ~/.ssh/known_hosts. ProxyJump из ~/.ssh/config учитывается."),
            CloudKind::S3 => tr("S3 (Amazon, MinIO, Cloudflare R2, Backblaze B2 и другие): адрес сервера, за ним можно указать бакет и папку — https://s3.example.com/bucket/folder. Логин — это Access key, пароль — Secret key. Без бакета откроется их список."),
            CloudKind::Ftp => tr("Для FTP укажите ftp://host:21 или ftps://host:21 (шифрование), логин и пароль."),
            _ => tr("Укажите URL сервера, логин и пароль (или пароль приложения / токен)."),
        };

        let editing_id = self.editing_id.clone();
        let mut prof_row = h_flex().gap_1p5().flex_wrap();
        for (i, p) in self.profiles.profiles.iter().enumerate() {
            let (id_open, id_edit, id_del, name_del) =
                (p.id.clone(), p.id.clone(), p.id.clone(), p.name.clone());
            prof_row = prof_row.child(
                h_flex()
                    .items_center()
                    .rounded_md()
                    .border_1()
                    .border_color(if editing_id.as_deref() == Some(p.id.as_str()) {
                        primary
                    } else {
                        border
                    })
                    .bg(secondary)
                    .child(
                        Button::new(("cprof", i))
                            .ghost()
                            .xsmall()
                            .label(format!("{} ({})", p.name, p.kind.label()))
                            .tooltip(tr("Открыть в панели"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let on_open = this.on_open.clone();
                                window.close_dialog(cx);
                                on_open(crate::cloud_vfs::root_of(&id_open), window, cx);
                            })),
                    )
                    .child(
                        Button::new(("cedit", i))
                            .ghost()
                            .xsmall()
                            .icon(Lucide::Pencil)
                            .named_tooltip(tr("Изменить"))
                            .disabled(!self.loaded || self.saving || self.testing)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.start_edit(&id_edit, window, cx);
                            })),
                    )
                    .child(
                        Button::new(("cdel", i))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip(tr("Отключить"))
                            .disabled(!self.loaded || self.saving)
                            .on_click(cx.listener(move |_, _, window, cx| {
                                cx.stop_propagation();
                                let (me, id) = (cx.entity().downgrade(), id_del.clone());
                                ask_remove(&name_del, window, cx, move |window, cx| {
                                    let _ = me.update(cx, |this, cx| this.disconnect(&id, window, cx));
                                });
                            })),
                    ),
            );
        }

        let field_label = |text: &'static str| div().text_xs().text_color(muted).child(tr(text));
        let editing = self.editing_id.is_some();
        let form = v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(kind_row)
            // Name + address on one line, login + secret + Add on the next:
            // every field has a persistent label and stays wide enough for its hint.
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(
                        v_flex()
                            .w(crate::ui::s(220.))
                            .flex_shrink_0()
                            .gap_0p5()
                            .child(field_label("Название"))
                            .child(Input::new(&self.name_in)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(field_label("Адрес"))
                            .child(Input::new(&self.url_in)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(field_label("Логин"))
                            .child(Input::new(&self.user_in)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(field_label("Пароль"))
                            .child(Input::new(&self.secret_in).mask_toggle()),
                    ),
            )
            .when(active_kind == CloudKind::Sftp, |d| d.child(Input::new(&self.key_in)))
            .when(active_kind == CloudKind::Sftp && !self.ssh_hosts.is_empty(), |d| {
                let hosts = self.ssh_hosts.iter().enumerate().map(|(i, h)| {
                    let alias = h.alias.clone();
                    Button::new(("cssh", i)).ghost().xsmall().label(h.alias.clone()).on_click(cx.listener(
                        move |this, _, window, cx| {
                            // The rest of the fields come from the config at every connection.
                            this.url_in.update(cx, |i, cx| i.set_value(alias.clone(), window, cx));
                            if this.name_in.read(cx).value().trim().is_empty() {
                                this.name_in.update(cx, |i, cx| i.set_value(alias.clone(), window, cx));
                            }
                            this.invalidate_test();
                            cx.notify();
                        },
                    ))
                });
                d.child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .child(div().text_xs().text_color(muted).child(tr("Из ~/.ssh/config:")))
                        .children(hosts),
                )
            })
            .child(div().text_xs().text_color(muted).child(kind_hint))
            .when(active_kind == CloudKind::Ftp, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(danger)
                        .child(tr("Внимание: обычный FTP передаёт логин и пароль без шифрования. Используйте ftps:// или другой протокол.")),
                )
            })
            .when(active_kind == CloudKind::Immich, |d| {
                let on = self.new_insecure_tls;
                d.child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .id("cinsecure-tls")
                                .gap_2()
                                .items_center()
                                .cursor_pointer()
                                .child(Checkbox::new("cinsecure-tls-box").checked(on))
                                .child(div().text_sm().child(tr("Не проверять сертификат (небезопасно)")))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.new_insecure_tls = !this.new_insecure_tls;
                                    this.invalidate_test();
                                    cx.notify();
                                })),
                        )
                        .when(on, |d| {
                            d.child(div().text_xs().text_color(danger).child(tr(
                                "Подлинность сервера не проверяется: возможен перехват ключа/пароля. Включайте только для своего сервера с самоподписанным сертификатом.",
                            )))
                        }),
                )
            });

        // Pinned outside the scroll container so Test/Save/Add buttons stay
        // visible even with a long account list or compact dialog height.
        let actions_bar = v_flex()
            .w_full()
            .flex_shrink_0()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(border)
            .when_some(self.test_status.clone(), |d, status| match status {
                Ok(msg) => d.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .text_color(success)
                        .child(Icon::new(Lucide::Check).size_4().text_color(success))
                        .child(div().min_w_0().child(msg)),
                ),
                Err(msg) => d.child(inline_error_banner(msg, cx)),
            })
            .when_some(self.error.clone(), |d, err| d.child(inline_error_banner(err, cx)))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1())
                    .when(editing, |d| {
                        d.child(
                            Button::new("ccancel")
                                .label(tr("Отмена"))
                                .disabled(self.saving)
                                .on_click(cx.listener(|this, _, window, cx| this.cancel_edit(window, cx))),
                        )
                    })
                    .child(
                        Button::new("ctest")
                            .label(if self.testing { tr("Проверка…") } else { tr("Проверить соединение") })
                            .disabled(self.saving || self.testing)
                            .on_click(cx.listener(|this, _, _, cx| this.test_connection(cx))),
                    )
                    .child(
                        Button::new("cadd")
                            .primary()
                            .label(if editing { tr("Сохранить") } else { tr("Добавить") })
                            .disabled(!self.loaded || self.saving)
                            .on_click(cx.listener(|this, _, window, cx| this.save_account(window, cx))),
                    ),
            );

        let accounts = if self.profiles.profiles.is_empty() {
            let hint: SharedString = if ftp_enabled {
                tr("Добавьте облако или FTP ниже — оно появится в боковой панели и на Главной и откроется как обычный диск.")
            } else {
                tr("Добавьте облако ниже — оно появится в боковой панели и на Главной и откроется как обычный диск.")
            }
            .into();
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .px_3()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(secondary)
                .child(Icon::new(Lucide::Cloud).size_4().flex_shrink_0().text_color(muted))
                .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(hint))
                .into_any_element()
        } else {
            v_flex()
                .w_full()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr("Нажмите на облако, чтобы открыть его в панели.")),
                )
                .child(prof_row)
                .into_any_element()
        };
        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .child(
                div()
                    .id("cloud-form-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_3()
                            .child(accounts)
                            .child(div().w_full().border_t_1().border_color(border))
                            .child(form),
                    ),
            )
            .child(actions_bar)
    }
}

/// Asks whether to trust the key of an unknown SFTP server (first connect).
/// A changed key never gets here: it is refused outright.
pub fn ask_host_key(req: crate::cloud_vfs::HostKeyRequest, window: &mut Window, cx: &mut App) {
    let q = req.query.clone();
    let reply = Rc::new(std::cell::RefCell::new(Some(req.reply)));
    let (yes, no) = (reply.clone(), reply);
    let body = trf(
        "Сервер {} (порт {}) подключается впервые. Тип ключа: {}. Отпечаток: {}. Сверьте отпечаток с тем, что показывает администратор сервера. Если доверять, ключ будет записан в ~/.ssh/known_hosts.",
        &[&q.host, &q.port, &q.key_type, &q.fingerprint],
    );
    window.open_centered(cx, move |dialog, _, cx| {
        let (yes, no) = (yes.clone(), no.clone());
        dialog
            .title(tr("Доверять ключу SFTP-сервера?"))
            .w(crate::ui::s(520.))
            .child(body.clone())
            // The question can come up while the user is typing elsewhere.
            .on_ok(|_, _, _| false)
            .on_cancel({
                let no = no.clone();
                move |_, _, _| {
                    if let Some(tx) = no.borrow_mut().take() {
                        let _ = tx.send(false);
                    }
                    true
                }
            })
            .footer(
                modal_footer(cx).child(div().flex_1()).child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .items_center()
                        .child(Button::new("hk-no").label(tr("Отмена")).on_click({
                            let no = no;
                            move |_, window, cx| {
                                if let Some(tx) = no.borrow_mut().take() {
                                    let _ = tx.send(false);
                                }
                                window.close_dialog(cx);
                            }
                        }))
                        .child(
                            Button::new("hk-yes")
                                .primary()
                                .label(tr("Доверять и подключиться"))
                                .on_click(move |_, window, cx| {
                                    if let Some(tx) = yes.borrow_mut().take() {
                                        let _ = tx.send(true);
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                ),
            )
    });
}

#[cfg(test)]
mod secret_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_silent_keychain_does_not_wipe_stored_secrets() {
        let down = |_: &str| Err("keychain is locked".to_string());
        let up = |_: &str| Ok("secret-tool:a".to_string());
        let kept = SecretOnDisk::Keep("secret-tool:a".into());
        // The password was read earlier and was not changed, but cannot be re-stored now.
        assert_eq!(secret_on_disk("pw", Some("secret-tool:a"), false, down), kept);
        // It could not be read, whether or not the keychain answers by now.
        assert_eq!(secret_on_disk("", Some("secret-tool:a"), false, down), kept);
        assert_eq!(secret_on_disk("", Some("secret-tool:a"), false, up), kept);
        // A new account has nothing stored; its password never goes to the file.
        assert_eq!(secret_on_disk("pw", None, true, down), SecretOnDisk::SessionOnly);
        assert_eq!(secret_on_disk("pw", Some(""), true, down), SecretOnDisk::SessionOnly);
        assert_eq!(secret_on_disk("pw", None, true, up), SecretOnDisk::Token("secret-tool:a".into()));
        // An account without a password on disk stays empty without clearing any session secret.
        assert_eq!(secret_on_disk("", None, false, down), SecretOnDisk::KeepEmpty);
    }

    #[test]
    fn changed_password_uses_session_fallback_and_warns_when_keychain_fails() {
        let down = |_: &str| Err("keychain is locked".to_string());
        // Editing an existing account's password while the keychain rejects writes
        // must keep the old disk reference AND signal a session-only fallback warning.
        assert_eq!(
            secret_on_disk("new-pw", Some("secret-tool:a"), true, down),
            SecretOnDisk::KeepSessionFallback("secret-tool:a".into())
        );

        // The session fallback secret must override a stale keychain password on reload.
        let id = "test-session-override-p1-4";
        session_secret_set(id, "new-pw");
        set_locked(id, true);
        let mut profiles = CloudProfiles {
            profiles: vec![CloudProfile {
                id: id.into(),
                name: "Cloud".into(),
                kind: CloudKind::Nextcloud,
                endpoint: "https://cloud.example".into(),
                username: "alice".into(),
                secret: "stale-old-pw".into(),
                root_path: String::new(),
                insecure_tls: false,
                key_file: String::new(),
                jumps: Vec::new(),
            }],
        };
        apply_session_secrets(&mut profiles);
        assert_eq!(profiles.find(id).unwrap().secret, "new-pw");
        assert!(!is_locked(id));
        session_secret_clear(id);
    }

    fn profile(id: &str, secret: &str) -> CloudProfile {
        CloudProfile {
            id: id.into(),
            name: format!("Cloud {id}"),
            kind: CloudKind::WebDav,
            endpoint: "https://cloud.example".into(),
            username: "alice".into(),
            secret: secret.into(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        }
    }

    #[test]
    fn kept_unlocked_secret_stays_in_session_when_keychain_fails() {
        let id = "test-keep-unlocked-a-p1-4";
        let sibling = "test-keep-unlocked-b-p1-4";
        session_secret_clear(id);
        session_secret_clear(sibling);
        set_locked(id, false);
        set_locked(sibling, false);

        // Both accounts were unlocked earlier in this session; clouds.json holds
        // their keychain references, and the keychain rejects re-protecting now.
        let stored = CloudProfiles {
            profiles: vec![profile(id, "secret-tool:a"), profile(sibling, "secret-tool:b")],
        };
        let mut to_save = CloudProfiles {
            profiles: vec![profile(id, "pw-a"), profile(sibling, "pw-b")],
        };
        let (updates, unsaved) = plan_profile_secrets(&mut to_save, &stored, &HashSet::new(), |_, _| {
            Err("keychain is locked".to_string())
        });
        assert!(unsaved.is_empty());
        assert_eq!(to_save.find(id).unwrap().secret, "secret-tool:a");
        assert_eq!(to_save.find(sibling).unwrap().secret, "secret-tool:b");
        apply_session_updates(updates);

        // A later reload finds the keychain locked and returns empty secrets for
        // both sibling accounts; the session copies win and keep them unlocked.
        let mut reloaded = CloudProfiles {
            profiles: vec![profile(id, ""), profile(sibling, "")],
        };
        set_locked(id, true);
        set_locked(sibling, true);
        apply_session_secrets(&mut reloaded);
        assert_eq!(reloaded.find(id).unwrap().secret, "pw-a");
        assert_eq!(reloaded.find(sibling).unwrap().secret, "pw-b");
        assert!(!is_locked(id));
        assert!(!is_locked(sibling));

        // A stale window saving with an older password for `sibling` must not
        // overwrite a newer session fallback secret already stored in memory.
        session_secret_set(sibling, "newer-pw-b");
        let mut stale = CloudProfiles {
            profiles: vec![profile(sibling, "old-stale-pw-b")],
        };
        let (stale_updates, _) = plan_profile_secrets(&mut stale, &stored, &HashSet::new(), |_, _| {
            Err("keychain is locked".to_string())
        });
        apply_session_updates(stale_updates);
        assert_eq!(session_secret_get(sibling).as_deref(), Some("newer-pw-b"));

        session_secret_clear(id);
        session_secret_clear(sibling);
    }
}

#[cfg(test)]
mod evict_tests {
    use super::*;
    use core::prelude::v1::test;

    fn profile(endpoint: &str, username: &str) -> CloudProfile {
        CloudProfile {
            id: "acc-sftp".into(),
            name: "SFTP".into(),
            kind: CloudKind::Sftp,
            endpoint: endpoint.into(),
            username: username.into(),
            secret: String::new(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        }
    }

    fn host(alias: &str, hostname: &str, user: Option<&str>, port: Option<u16>) -> crate::sshconfig::SshHost {
        crate::sshconfig::SshHost {
            alias: alias.into(),
            hostname: hostname.into(),
            user: user.map(str::to_string),
            port,
            identity_file: None,
            has_extra: false,
            needs_proxy: false,
            jump: None,
        }
    }

    #[test]
    fn evict_targets_include_resolved_ssh_alias_only_when_it_changes() {
        let p = profile("prod", "");
        let hosts = vec![host("prod", "10.0.0.5", Some("deploy"), Some(2222))];
        let targets = evict_targets_for_sftp(&p, &hosts);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].endpoint, "prod");
        assert_eq!(targets[1].endpoint, "10.0.0.5:2222");
        assert_eq!(targets[1].username, "deploy");

        // An alias that resolves to the same endpoint and username adds no extra target.
        let resolved = profile("10.0.0.5:22", "bob");
        let same = vec![host("10.0.0.5", "10.0.0.5", Some("deploy"), Some(22))];
        assert_eq!(evict_targets_for_sftp(&resolved, &same).len(), 1);
        // A non-matching alias adds nothing either.
        assert_eq!(evict_targets_for_sftp(&p, &[host("other", "10.0.0.9", None, None)]).len(), 1);

        // Non-SFTP profiles never consult SSH config aliases.
        let mut nc = p.clone();
        nc.kind = CloudKind::Nextcloud;
        assert_eq!(evict_targets_for_sftp(&nc, &hosts).len(), 1);
    }
}

#[cfg(test)]
mod light_cache_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn stale_refresh_does_not_overwrite_after_invalidation_and_guard_resets() {
        invalidate_light_cache();
        let gen_before = LIGHT_CACHE_GEN.load(std::sync::atomic::Ordering::Acquire);
        // Simulate save_profiles invalidating while a background refresh is mid-flight.
        invalidate_light_cache();
        assert!(
            !commit_light_refresh(gen_before, CloudProfiles::default(), None),
            "stale background refresh must be discarded after invalidation"
        );
        assert!(LIGHT_PROFILES_CACHE.lock().unwrap().is_none());

        // Verify current generation commits cleanly.
        let gen_now = LIGHT_CACHE_GEN.load(std::sync::atomic::Ordering::Acquire);
        assert!(commit_light_refresh(gen_now, CloudProfiles::default(), None));
        assert!(LIGHT_PROFILES_CACHE.lock().unwrap().is_some());
        invalidate_light_cache();

        // Verify RAII guard clears LIGHT_REFRESHING even on unwind.
        LIGHT_REFRESHING.store(true, std::sync::atomic::Ordering::Release);
        let _ = std::panic::catch_unwind(|| {
            let _guard = ResetRefreshing;
            panic!("simulated panic in refresh thread");
        });
        assert!(!LIGHT_REFRESHING.load(std::sync::atomic::Ordering::Acquire));
    }
}

#[cfg(test)]
mod profile_edit_tests {
    use super::*;
    use core::prelude::v1::test;

    fn sample(id: &str) -> CloudProfile {
        CloudProfile {
            id: id.into(),
            name: "Old".into(),
            kind: CloudKind::Nextcloud,
            endpoint: "https://old.example".into(),
            username: "alice".into(),
            secret: "old-secret".into(),
            root_path: "/old".into(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        }
    }

    #[test]
    fn edit_updates_profile_in_place_without_changing_id_or_duplicating() {
        let mut profiles = CloudProfiles { profiles: vec![sample("a"), sample("b")] };
        let mut updated = sample("ignored-new-id");
        updated.name = "New".into();
        updated.kind = CloudKind::WebDav;
        updated.endpoint = "https://new.example".into();
        updated.username = "bob".into();
        updated.insecure_tls = true;
        updated.secret = "new-secret".into();

        assert!(apply_edit_profile(&mut profiles, "a", updated, true));
        assert_eq!(profiles.profiles.len(), 2);
        let edited = profiles.find("a").expect("edited profile keeps its id");
        assert_eq!(edited.id, "a");
        assert_eq!(edited.name, "New");
        assert_eq!(edited.kind, CloudKind::WebDav);
        assert_eq!(edited.endpoint, "https://new.example");
        assert_eq!(edited.username, "bob");
        assert!(edited.insecure_tls);
        assert_eq!(edited.secret, "new-secret");
        assert_eq!(profiles.find("b").unwrap().name, "Old");
    }

    #[test]
    fn empty_secret_keeps_saved_secret_and_new_secret_replaces_it() {
        let mut profiles = CloudProfiles { profiles: vec![sample("a")] };

        let mut updated = sample("a");
        updated.name = "Renamed".into();
        updated.secret.clear();
        assert!(apply_edit_profile(&mut profiles, "a", updated, true));
        let edited = profiles.find("a").unwrap();
        assert_eq!(edited.name, "Renamed");
        assert_eq!(edited.secret, "old-secret");

        let mut updated = sample("a");
        updated.secret = "brand-new".into();
        assert!(apply_edit_profile(&mut profiles, "a", updated, true));
        assert_eq!(profiles.find("a").unwrap().secret, "brand-new");
    }

    #[test]
    fn unknown_id_returns_false_without_mutating_profiles() {
        let mut profiles = CloudProfiles { profiles: vec![sample("a")] };
        let before = profiles.profiles.clone();
        assert!(!apply_edit_profile(&mut profiles, "missing", sample("missing"), true));
        assert_eq!(profiles.profiles, before);
    }

    #[test]
    fn immich_test_connection_hits_network_and_fails_on_closed_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut profile = sample("immich-closed");
        profile.kind = CloudKind::Immich;
        profile.endpoint = format!("http://127.0.0.1:{port}");
        profile.username.clear();
        profile.secret = "bad-api-key".into();
        assert_eq!(test_probe_path(CloudKind::Immich), "Albums");
        assert!(
            test_profile_blocking(&profile).is_err(),
            "Immich test connection must hit the network and fail on a closed port"
        );
    }

    #[test]
    fn sftp_test_connection_initializes_host_key_prompt() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut profile = sample("sftp-closed");
        profile.kind = CloudKind::Sftp;
        profile.endpoint = format!("127.0.0.1:{port}");
        profile.username = "tester".into();
        profile.secret = "pw".into();
        let res = test_profile_blocking(&profile);
        assert!(res.is_err(), "closed localhost port must fail to connect");
        assert!(
            folderfox_cloud::sftp::has_host_key_prompt(),
            "SFTP test connection must initialize the host-key prompt via cloud_vfs::usable"
        );
    }
}

#[cfg(test)]
mod profile_race_tests {
    use super::*;
    use core::prelude::v1::test;

    fn p(id: &str, name: &str, secret: &str) -> CloudProfile {
        CloudProfile {
            id: id.into(),
            name: name.into(),
            kind: CloudKind::WebDav,
            endpoint: "https://cloud.example".into(),
            username: "alice".into(),
            secret: secret.into(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        }
    }

    fn tokenize(_: &str, secret: &str) -> Result<String, String> {
        Ok(format!("tok:{secret}"))
    }

    fn read(file: &std::path::Path) -> CloudProfiles {
        crate::util::load_json_resilient(file)
    }

    #[test]
    fn stale_add_and_edit_preserve_profiles_from_other_windows() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clouds.json");
        let a = p("race-a", "A", "tok:a");
        let b_old = p("race-b", "B old", "tok:b");
        crate::util::write_json_atomic(&file, &CloudProfiles { profiles: vec![a, b_old] }, true).unwrap();

        // This window's snapshot does not know about profile A added elsewhere.
        let stale = CloudProfiles { profiles: vec![p("race-b", "B old", "b-secret")] };
        assert!(stale.find("race-a").is_none());

        let mut b_new = p("race-b", "B new", "b-secret-new");
        b_new.endpoint = "https://new.example".into();
        let changed: HashSet<String> = ["race-b".to_string()].into_iter().collect();
        let edited = mutate_profiles_in(
            &file,
            ProfileUpdate::Update {
                profile: b_new,
                expected_disk: p("race-b", "B old", "tok:b"),
                expected_secret_gen: secret_gen_of("race-b"),
            },
            &changed,
            tokenize,
        )
        .unwrap();
        assert_eq!(edited.saved_id.as_deref(), Some("race-b"));
        let after_edit = read(&file);
        let kept_a = after_edit.find("race-a").expect("profile A must survive an edit in another window");
        assert_eq!((kept_a.name.as_str(), kept_a.secret.as_str()), ("A", "tok:a"));
        let edited_b = after_edit.find("race-b").unwrap();
        assert_eq!(edited_b.name, "B new");
        assert_eq!(edited_b.secret, "tok:b-secret-new");

        // Adding profile B from a stale snapshot that still lacks A keeps A.
        let c = p("race-c", "C", "c-secret");
        let added = mutate_profiles_in(
            &file,
            ProfileUpdate::Insert(c),
            &["race-c".to_string()].into_iter().collect(),
            tokenize,
        )
        .unwrap();
        assert!(added.unsaved.is_empty());
        assert_eq!(added.saved_id.as_deref(), Some("race-c"));
        let after_add = read(&file);
        assert_eq!(after_add.find("race-a").unwrap().secret, "tok:a");
        assert!(after_add.find("race-b").is_some());
        assert_eq!(after_add.find("race-c").unwrap().secret, "tok:c-secret");
    }

    #[test]
    fn stale_disconnect_preserves_profiles_from_other_windows() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clouds.json");
        let a = p("race-drop-a", "A", "tok:a");
        let b = p("race-drop-b", "B", "tok:b");
        crate::util::write_json_atomic(&file, &CloudProfiles { profiles: vec![a.clone(), b] }, true).unwrap();

        // A stale snapshot has A but not the profile B saved by another window.
        let stale = CloudProfiles { profiles: vec![a] };
        assert!(stale.find("race-drop-b").is_none());

        let removed = mutate_profiles_in(
            &file,
            ProfileUpdate::Remove("race-drop-a".into()),
            &HashSet::new(),
            tokenize,
        )
        .unwrap();
        assert_eq!(removed.removed.as_ref().map(|p| p.id.as_str()), Some("race-drop-a"));
        let after = read(&file);
        assert!(after.find("race-drop-a").is_none());
        let kept_b = after.find("race-drop-b").expect("profile B must survive a disconnect in another window");
        assert_eq!((kept_b.name.as_str(), kept_b.secret.as_str()), ("B", "tok:b"));
    }

    #[test]
    fn unchanged_password_edit_detects_concurrent_conflict_and_preserves_session_secret() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clouds.json");
        // Initial profile on disk.
        let initial = p("acc-conflict", "Old name", "tok:old-pw");
        crate::util::write_json_atomic(&file, &CloudProfiles { profiles: vec![initial.clone()] }, true).unwrap();
        let gen_at_load = secret_gen_of("acc-conflict");
        session_secret_clear("acc-conflict");

        // Window 1 changes BOTH endpoint and password.
        let mut w1 = p("acc-conflict", "Old name", "new-pw");
        w1.endpoint = "https://new-server.example".into();
        let w1_changed: HashSet<String> = ["acc-conflict".to_string()].into_iter().collect();
        mutate_profiles_in(
            &file,
            ProfileUpdate::Update {
                profile: w1,
                expected_disk: initial.clone(),
                expected_secret_gen: gen_at_load,
            },
            &w1_changed,
            tokenize,
        )
        .unwrap();

        // Window 2 still holds the old snapshot (old endpoint), edits only name
        // and tries to save: must fail with conflict rather than pairing the
        // old endpoint with Window 1's new password.
        let stale_edit = p("acc-conflict", "Renamed", "");
        let mut protect_called = false;
        let conflict = mutate_profiles_in(
            &file,
            ProfileUpdate::Update {
                profile: stale_edit,
                expected_disk: initial,
                expected_secret_gen: gen_at_load,
            },
            &HashSet::new(),
            |_, _| {
                protect_called = true;
                Ok("tok:stale".into())
            },
        );
        assert!(conflict.is_err(), "conflicting stale edit must be rejected");
        assert!(!protect_called, "conflicting edit must not call protect()");
        let after = read(&file);
        let acc = after.find("acc-conflict").unwrap();
        assert_eq!(acc.endpoint, "https://new-server.example");
        assert_eq!(acc.secret, "tok:new-pw");

        // Session-only secret (empty on disk) must NOT be cleared when editing
        // without changing the password.
        let mem_only = p("acc-mem", "Mem", "");
        crate::util::write_json_atomic(&file, &CloudProfiles { profiles: vec![mem_only.clone()] }, true).unwrap();
        session_secret_set("acc-mem", "live-session-pw");
        let mem_edit = p("acc-mem", "Mem Renamed", "");
        mutate_profiles_in(
            &file,
            ProfileUpdate::Update {
                profile: mem_edit,
                expected_disk: mem_only,
                expected_secret_gen: secret_gen_of("acc-mem"),
            },
            &HashSet::new(),
            tokenize,
        )
        .unwrap();
        assert_eq!(session_secret_get("acc-mem").as_deref(), Some("live-session-pw"));
        session_secret_clear("acc-mem");
    }

    #[test]
    fn duplicate_insert_id_is_disambiguated_and_corrupt_file_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clouds.json");
        let first = p("cloud-1", "First", "pw1");
        let second = p("cloud-1", "Second", "pw2");
        let c1: HashSet<String> = ["cloud-1".to_string()].into_iter().collect();
        let m1 = mutate_profiles_in(&file, ProfileUpdate::Insert(first), &c1, tokenize).unwrap();
        let m2 = mutate_profiles_in(&file, ProfileUpdate::Insert(second), &c1, tokenize).unwrap();
        assert_eq!(m1.saved_id.as_deref(), Some("cloud-1"));
        assert_eq!(m2.saved_id.as_deref(), Some("cloud-1-1"));
        let after = read(&file);
        assert_eq!(after.profiles.len(), 2);
        assert_eq!(after.find("cloud-1").unwrap().name, "First");
        let other = after.find("cloud-1-1").unwrap();
        assert_eq!(other.name, "Second");
        assert_eq!(other.secret, "tok:pw2");

        // Corrupt clouds.json must remain untouched by read-only loads and fail
        // closed on subsequent mutations.
        std::fs::write(&file, b"{not valid json").unwrap();
        assert!(load_profiles_read_only(&file).profiles.is_empty());
        assert!(file.exists(), "read-only load must not quarantine clouds.json");
        assert!(mutate_profiles_in(&file, ProfileUpdate::Remove("cloud-1".into()), &HashSet::new(), tokenize).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"{not valid json");
    }
}
