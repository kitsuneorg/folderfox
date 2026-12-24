//! Self-hosted Clouds (Nextcloud, WebDAV, Immich, Cloudreve) & FTP: the
//! account store (`clouds.json` + keychain) and the dialog that adds and
//! removes accounts. Browsing happens in the file pane (`cloud_vfs`).

use crate::ui::{CenteredDialog as _, ResizableSpec};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use folderfox_cloud::{CloudKind, CloudProfile, CloudProfiles};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use std::collections::HashMap;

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
/// invalidated on `save_profiles` and refreshed off the UI thread when
/// `clouds.json` is modified externally).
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
                        let reloaded: CloudProfiles = crate::util::load_json_resilient(&f);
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
    let loaded: CloudProfiles = file.map(|f| crate::util::load_json_resilient(&f)).unwrap_or_default();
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

pub fn load_profiles() -> CloudProfiles {
    let mut profiles: CloudProfiles = profiles_file()
        .map(|f| crate::util::load_json_resilient(&f))
        .unwrap_or_default();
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
    for p in &mut profiles.profiles {
        if p.secret.is_empty()
            && let Some(s) = session_secret_get(&p.id)
        {
            p.secret = s;
        }
    }
    profiles
}

/// What to do with the secret of one account when `clouds.json` is written.
#[derive(Debug, PartialEq, Eq)]
enum SecretOnDisk {
    /// The keychain took it: write this token.
    Token(String),
    /// Write again what the file already holds for the account.
    Keep(String),
    /// Nothing can be written: the secret lasts until the program is closed.
    SessionOnly,
}

/// `stored` is what `clouds.json` holds for the account now. It is dropped only
/// for a new token, never because the keychain did not answer: the password is
/// still in there, and without the reference it could not be found again.
fn secret_on_disk(
    secret: &str,
    stored: Option<&str>,
    protect: impl FnOnce(&str) -> Result<String, String>,
) -> SecretOnDisk {
    let stored = stored.filter(|s| !s.is_empty());
    // No password in memory: it could not be read, or there is none. The
    // window cannot empty the password of an account, only remove the account.
    if secret.is_empty() {
        return stored.map_or(SecretOnDisk::Token(String::new()), |s| SecretOnDisk::Keep(s.to_string()));
    }
    match (protect(secret), stored) {
        (Ok(token), _) => SecretOnDisk::Token(token),
        // Nor can it change one, so what is stored still fits.
        (Err(_), Some(s)) => SecretOnDisk::Keep(s.to_string()),
        (Err(_), None) => SecretOnDisk::SessionOnly,
    }
}

/// Writes `clouds.json`. Secrets are stored only through the system keychain;
/// when that fails, an account keeps the reference it already has, and the
/// secret of a new one is kept in memory for this session and NOT written to
/// disk. Returns the names of profiles whose secret was not saved, or the
/// error when `clouds.json` could not be written. Blocks (keychain + disk).
fn save_profiles(p: &CloudProfiles) -> Result<Vec<String>, String> {
    let mut unsaved = Vec::new();
    let mut to_save = p.clone();
    // Read again: the cached list may miss what another window has saved.
    let stored: CloudProfiles = profiles_file().map(|f| crate::util::load_json_resilient(&f)).unwrap_or_default();
    for prof in &mut to_save.profiles {
        let old = stored.find(&prof.id).map(|o| o.secret.as_str());
        match secret_on_disk(&prof.secret, old, |secret| protect_for_disk(&prof.id, secret)) {
            SecretOnDisk::Token(token) => {
                session_secret_clear(&prof.id);
                prof.secret = token;
            }
            SecretOnDisk::Keep(old) => {
                // Still usable while the keychain is away.
                if !prof.secret.is_empty() {
                    session_secret_set(&prof.id, &prof.secret);
                }
                prof.secret = old;
            }
            SecretOnDisk::SessionOnly => {
                session_secret_set(&prof.id, &prof.secret);
                prof.secret = String::new();
                unsaved.push(prof.name.clone());
            }
        }
    }
    let written = match profiles_file() {
        Some(f) => crate::util::write_json_atomic(&f, &to_save, true).map_err(|e| e.to_string()),
        None => Err(tr("нет папки настроек").to_string()),
    };
    invalidate_light_cache();
    crate::cloud_vfs::invalidate_accounts();
    written.map(|()| unsaved)
}

/// Asks before an account is forgotten together with its password.
pub fn ask_remove(name: &str, window: &mut Window, cx: &mut App, go: impl Fn(&mut Window, &mut App) + 'static) {
    let (go, text) = (Rc::new(go), trf("Аккаунт «{}» и сохранённый пароль будут удалены. Файлы в облаке останутся.", &[&name]));
    window.open_centered(cx, move |dialog, _, _| {
        let go = go.clone();
        dialog.title(tr("Отключить облако?")).w(crate::ui::s(460.)).child(div().child(text.clone())).footer(
            h_flex()
                .w_full()
                .gap_2()
                .justify_end()
                .child(
                    Button::new("cloud-ask-no").label(tr("Отмена")).on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(Button::new("cloud-ask-yes").primary().label(tr("Отключить")).on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    go(window, cx);
                })),
        )
    });
}

/// Removes a saved cloud/FTP profile and its stored secret. Blocks (keychain +
/// disk); call from a background worker.
fn remove_profile_blocking(id: &str) -> Result<(), String> {
    let mut profiles = load_profiles();
    if profiles.remove(id) {
        // The list goes first: the keychain entry is dropped only once the
        // account is really gone from the file.
        save_profiles(&profiles)?;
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
    window.open_resizable_centered(cx, ResizableSpec::design(700., 500., 520., 320.), move |dialog, _, _| {
        dialog
            .title(tr("Облака и серверы"))
            .child(view.clone())
    });
}

struct CloudModal {
    on_open: OpenAccount,
    profiles: CloudProfiles,
    /// Full profiles (with secrets) are still loading in the background.
    loaded: bool,
    /// A save is running in the background.
    saving: bool,
    error: Option<String>,
    new_kind: CloudKind,
    new_insecure_tls: bool,
    name_in: Entity<InputState>,
    url_in: Entity<InputState>,
    user_in: Entity<InputState>,
    secret_in: Entity<InputState>,
    key_in: Entity<InputState>,
    ssh_hosts: Vec<crate::sshconfig::SshHost>,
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

impl CloudModal {
    fn new(on_open: OpenAccount, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name_in = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название (напр. Мой Immich)")));
        let url_in = cx.new(|cx| InputState::new(window, cx).placeholder(url_placeholder(CloudKind::Nextcloud)));
        let user_in = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Логин или email")));
        let secret_in = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Пароль / API-ключ")).masked(true));
        let key_in = cx.new(|cx| InputState::new(window, cx).placeholder(tr("SFTP: файл приватного ключа (необязательно)")));
        // Show the account list immediately, then unlock secrets off the UI thread.
        let light = load_profiles_light();
        cx.spawn(async move |this, cx| {
            let full = cx.background_executor().spawn(async { load_profiles() }).await;
            let _ = this.update(cx, |this, cx| {
                if !this.loaded {
                    this.profiles = full;
                    this.loaded = true;
                    cx.notify();
                }
            });
        })
        .detach();
        Self {
            on_open,
            profiles: light,
            loaded: false,
            saving: false,
            error: None,
            new_kind: CloudKind::Nextcloud,
            new_insecure_tls: false,
            name_in,
            url_in,
            user_in,
            secret_in,
            key_in,
            ssh_hosts: crate::sshconfig::hosts().into_iter().take(24).collect(),
        }
    }

    fn disconnect(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.loaded || self.saving {
            return;
        }
        if self.profiles.remove(id) {
            let profiles = self.profiles.clone();
            let id = id.to_string();
            self.saving = true;
            cx.notify();
            cx.spawn(async move |this, cx| {
                let id_bg = id.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let saved = save_profiles(&profiles);
                        if saved.is_ok() {
                            #[cfg(target_os = "linux")]
                            crate::linux_vault::clear_secret(&id_bg);
                            session_secret_clear(&id_bg);
                        }
                        saved
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.saving = false;
                    if let Err(e) = result {
                        this.error = Some(trf(
                            "Не удалось сохранить список облаков: {}",
                            &[&crate::i18n::say(&e)],
                        ));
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
        let (muted, border, secondary, danger) =
            (theme.muted_foreground, theme.border, theme.secondary, theme.danger);

        let ftp_enabled = crate::settings::General::get(cx).ui.feat_ftp;
        if !ftp_enabled && self.new_kind == CloudKind::Ftp {
            self.new_kind = CloudKind::Nextcloud;
        }
        let mut kinds = vec![CloudKind::Nextcloud, CloudKind::Immich, CloudKind::Cloudreve, CloudKind::WebDav];
        if ftp_enabled {
            kinds.push(CloudKind::Ftp);
        }
        kinds.extend([CloudKind::Sftp, CloudKind::S3]);
        let mut kind_row = h_flex().gap_1().flex_wrap();
        for (i, kind) in kinds.into_iter().enumerate() {
            kind_row = kind_row.child(
                Button::new(("ckind", i))
                    .small()
                    .label(kind.label())
                    .selected(self.new_kind == kind)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.new_kind = kind;
                        this.url_in.update(cx, |i, cx| i.set_placeholder(url_placeholder(kind), window, cx));
                        cx.notify();
                    })),
            );
        }

        let kind_hint = match self.new_kind {
            CloudKind::Immich => tr("Immich: URL (https://imm.example.com) + API-ключ (логин пусто) ИЛИ Email + Пароль."),
            CloudKind::Cloudreve => tr("Cloudreve v4: URL сервера + Email и пароль аккаунта (или токен доступа без логина). Для v3 и WebDAV: URL/dav + логин и пароль WebDAV."),
            CloudKind::Sftp => tr("SFTP: сервер (host, host:порт или алиас из ~/.ssh/config) и логин; пароль ИЛИ файл ключа (тогда пароль — это фраза ключа). Без них используются ssh-agent и ключи из ~/.ssh. Ключ сервера проверяется по ~/.ssh/known_hosts. ProxyJump из ~/.ssh/config учитывается."),
            CloudKind::S3 => tr("S3 (Amazon, MinIO, Cloudflare R2, Backblaze B2 и другие): адрес сервера, за ним можно указать бакет и папку — https://s3.example.com/bucket/folder. Логин — это Access key, пароль — Secret key. Без бакета откроется их список."),
            CloudKind::Ftp => tr("Для FTP укажите ftp://host:21 или ftps://host:21 (шифрование), логин и пароль."),
            _ => tr("Укажите URL сервера, логин и пароль (или пароль приложения / токен)."),
        };

        let mut prof_row = h_flex().gap_1p5().flex_wrap();
        for (i, p) in self.profiles.profiles.iter().enumerate() {
            let (id_open, id_del, name_del) = (p.id.clone(), p.id.clone(), p.name.clone());
            prof_row = prof_row.child(
                h_flex()
                    .items_center()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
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
                        Button::new(("cdel", i))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip(tr("Отключить"))
                            .disabled(!self.loaded || self.saving)
                            .on_click(cx.listener(move |_, _, window, cx| {
                                cx.stop_propagation();
                                let (me, id) = (cx.entity().downgrade(), id_del.clone());
                                ask_remove(&name_del, window, cx, move |_, cx| {
                                    let _ = me.update(cx, |this, cx| this.disconnect(&id, cx));
                                });
                            })),
                    ),
            );
        }

        let field_label = |text: &'static str| div().text_xs().text_color(muted).child(tr(text));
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
                    )
                    .child(
                        Button::new("cadd")
                            .primary()
                            .label(tr("Добавить"))
                            .disabled(!self.loaded || self.saving)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if !this.loaded || this.saving {
                                    return;
                                }
                                let name = this.name_in.read(cx).value().trim().to_string();
                                let endpoint = this.url_in.read(cx).value().trim().to_string();
                                if name.is_empty() || endpoint.is_empty() {
                                    this.error = Some(tr("Укажите название и URL сервера.").into());
                                    cx.notify();
                                    return;
                                }
                                this.error = None;
                                let ts = SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .map(|d| d.as_millis())
                                    .unwrap_or(0);
                                let id = format!("cloud-{ts}");
                                let new_id = id.clone();
                                this.profiles.upsert(CloudProfile {
                                    id,
                                    name,
                                    kind: this.new_kind,
                                    endpoint,
                                    username: this.user_in.read(cx).value().trim().to_string(),
                                    secret: this.secret_in.read(cx).value().trim().to_string(),
                                    root_path: String::new(),
                                    insecure_tls: this.new_kind == CloudKind::Immich && this.new_insecure_tls,
                                    key_file: if this.new_kind == CloudKind::Sftp { this.key_in.read(cx).value().trim().to_string() } else { String::new() },
                                    jumps: Vec::new(),
                                });
                                this.saving = true;
                                cx.notify();
                                let profiles = this.profiles.clone();
                                let new_id_bg = new_id.clone();
                                cx.spawn_in(window, async move |this, cx| {
                                    let result = cx
                                        .background_executor()
                                        .spawn(async move { save_profiles(&profiles) })
                                        .await;
                                    let _ = this.update_in(cx, |this, window, cx| {
                                        this.saving = false;
                                        match result {
                                            Ok(unsaved) => {
                                                if !unsaved.is_empty() {
                                                    window.push_notification(
                                                        tr("Пароль/ключ не сохранён: системное хранилище секретов недоступно. Он действует только до закрытия FolderFox."),
                                                        cx,
                                                    );
                                                }
                                                this.new_insecure_tls = false;
                                                this.name_in.update(cx, |i, cx| i.set_value("", window, cx));
                                                this.url_in.update(cx, |i, cx| i.set_value("", window, cx));
                                                this.user_in.update(cx, |i, cx| i.set_value("", window, cx));
                                                this.secret_in.update(cx, |i, cx| i.set_value("", window, cx));
                                                this.key_in.update(cx, |i, cx| i.set_value("", window, cx));
                                                cx.refresh_windows();
                                            }
                                            Err(e) => {
                                                this.profiles.remove(&new_id_bg);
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
                            })),
                    ),
            )
            .when(self.new_kind == CloudKind::Sftp, |d| d.child(Input::new(&self.key_in)))
            .when(self.new_kind == CloudKind::Sftp && !self.ssh_hosts.is_empty(), |d| {
                let hosts = self.ssh_hosts.iter().enumerate().map(|(i, h)| {
                    let alias = h.alias.clone();
                    Button::new(("cssh", i)).ghost().xsmall().label(h.alias.clone()).on_click(cx.listener(
                        move |this, _, window, cx| {
                            // The rest of the fields come from the config at every connection.
                            this.url_in.update(cx, |i, cx| i.set_value(alias.clone(), window, cx));
                            if this.name_in.read(cx).value().trim().is_empty() {
                                this.name_in.update(cx, |i, cx| i.set_value(alias.clone(), window, cx));
                            }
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
            .when(self.new_kind == CloudKind::Ftp, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(danger)
                        .child(tr("Внимание: обычный FTP передаёт логин и пароль без шифрования. Используйте ftps:// или другой протокол.")),
                )
            })
            .when(self.new_kind == CloudKind::Immich, |d| {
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
                                    cx.notify();
                                })),
                        )
                        .when(on, |d| {
                            d.child(div().text_xs().text_color(danger).child(tr(
                                "Подлинность сервера не проверяется: возможен перехват ключа/пароля. Включайте только для своего сервера с самоподписанным сертификатом.",
                            )))
                        }),
                )
            })
            .when_some(self.error.clone(), |d, err| {
                d.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(danger)
                        .bg(danger.opacity(0.12))
                        .text_xs()
                        .text_color(danger)
                        .child(err),
                )
            })
            .child(div().text_xs().text_color(muted).child(if self.profiles.profiles.is_empty() {
                tr("Добавьте облако или FTP выше — оно появится в боковой панели и на Главной и откроется как обычный диск.")
            } else {
                tr("Нажмите на облако, чтобы открыть его в панели.")
            }))
            .when(!self.profiles.profiles.is_empty(), |d| d.child(prof_row));
        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .child(div().id("cloud-form-scroll").flex_1().min_h_0().overflow_y_scroll().child(form))
            .child(
                h_flex().justify_end().child(
                    Button::new("cclose")
                        .small()
                        .label(tr("Закрыть"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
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
    window.open_centered(cx, move |dialog, _, _| {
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
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("hk-no").label(tr("Отмена")).on_click({
                        let no = no;
                        move |_, window, cx| {
                            if let Some(tx) = no.borrow_mut().take() {
                                let _ = tx.send(false);
                            }
                            window.close_dialog(cx);
                        }
                    }))
                    .child(Button::new("hk-yes").primary().label(tr("Доверять и подключиться")).on_click(move |_, window, cx| {
                        if let Some(tx) = yes.borrow_mut().take() {
                            let _ = tx.send(true);
                        }
                        window.close_dialog(cx);
                    })),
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
        // The password was read earlier, but cannot be stored again now.
        assert_eq!(secret_on_disk("pw", Some("secret-tool:a"), down), kept);
        // It could not be read, whether or not the keychain answers by now.
        assert_eq!(secret_on_disk("", Some("secret-tool:a"), down), kept);
        assert_eq!(secret_on_disk("", Some("secret-tool:a"), up), kept);
        // A new account has nothing stored; its password never goes to the file.
        assert_eq!(secret_on_disk("pw", None, down), SecretOnDisk::SessionOnly);
        assert_eq!(secret_on_disk("pw", Some(""), down), SecretOnDisk::SessionOnly);
        assert_eq!(secret_on_disk("pw", None, up), SecretOnDisk::Token("secret-tool:a".into()));
        // An account without a password stays without one.
        assert_eq!(secret_on_disk("", None, down), SecretOnDisk::Token(String::new()));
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
