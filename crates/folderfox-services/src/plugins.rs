//! Plugins: separate programs FolderFox starts when one of their actions is
//! used. This file has the installed list, installing and removing, and the
//! running processes; the words exchanged are in `crates/folderfox-plugin`,
//! the dialogs and the settings page in `plugins_ui` of the program.
//!
//! Jobs of a plugin are ordinary jobs of the operations list. A plugin leaves
//! when it has nothing to do and is started again when needed.
//!
//! Only packages signed with the release key are installed. The package and
//! its signature stay next to the files, and before every start the files are
//! compared with them: a replaced program or an added library is not run.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{Duration, Instant};

use folderfox_plugin::{
    API, Capability, Field, FromPlugin, MAX_LINE, Manifest, Permission, Phase, RESUME_FILE, SearchHit, ToPlugin,
    Values, VfsEntry,
};

use crate::i18n::{tr, trf};
use crate::ops::Job;

/// Largest package and its contents.
const MAX_PACKAGE: u64 = 64 * 1024 * 1024;
const MAX_UNPACKED: u64 = 256 * 1024 * 1024;
const MAX_FILES: usize = 64;
/// The package a plugin was installed from and its signature, in its folder.
/// Names in a package never start with a dot.
const PACKAGE: &str = ".package.zip";
const SIGNATURE: &str = ".package.minisig";
/// Marks a plugin installed locally in Developer Mode (never signed by KitsuneOrg).
const DEV_LOCAL: &str = ".dev-local";
/// Caps for host actions and plugin bridge payloads.
const MAX_COPY_TEXT: usize = 256 * 1024;
const MAX_PREVIEW_BODY: usize = 256 * 1024;
const MAX_PREVIEW_PROPERTIES: usize = 64;
const MAX_OPEN_URL: usize = 2048;
/// Time a plugin has to save its state after its input is closed.
const LEAVE: Duration = Duration::from_secs(5);
const MAX_JOBS: usize = 2000;

pub use crate::plugin_vfs::Prefs;

/// A plugin FolderFox offers to install. Its versions are releases of their
/// own (`plugin_updates`), signed like the program itself.
pub struct Offer {
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    pub permissions: &'static [Permission],
}

pub const CATALOG: [Offer; 2] = [
    Offer {
        id: "downloader",
        name: "Загрузчик",
        about: "Скачивает файлы в несколько потоков с докачкой, торренты, видео и галереи с сайтов. Принимает ссылки из браузера.",
        permissions: &[Permission::Network, Permission::Files, Permission::Programs, Permission::Browser],
    },
    Offer {
        id: "semantic",
        name: "Умный поиск",
        about: "Локальный поиск по смыслу среди текстов, кода, документов, фото и медиа (EmbeddingGemma 2). Модель скачивается отдельно.",
        permissions: &[Permission::Network, Permission::Files, Permission::Programs],
    },
];

#[derive(Clone, Debug)]
pub struct Installed {
    pub manifest: Manifest,
    pub dir: PathBuf,
    /// The files are those of a package we signed. Checked again before every
    /// start; here for the interface.
    pub sound: bool,
    /// Installed locally in Developer Mode (`.dev-local` marker, no signature).
    pub dev_local: bool,
}

impl Installed {
    /// Can be run by this FolderFox as a signed official plugin.
    #[cfg(test)]
    pub fn usable(&self) -> bool {
        self.sound && fits(&self.manifest) && !self.revoked()
    }

    /// Can be run with these settings: signed plugins need their signature,
    /// local Developer Mode plugins need the unsigned-local toggle.
    pub fn usable_for(&self, prefs: &Prefs) -> bool {
        if self.sound {
            fits(&self.manifest) && !self.revoked()
        } else if self.dev_local {
            prefs.allow_unsigned_local && fits(&self.manifest)
        } else {
            false
        }
    }

    /// A version with a known hole: it waits for an update.
    pub fn revoked(&self) -> bool {
        crate::plugin_updates::cached().is_some_and(|i| i.revoked(&self.manifest.id, &self.manifest.version))
    }
}

pub enum Event {
    /// A message of a plugin: its name and the text.
    Say(String, String),
    Open(PathBuf),
    Refresh(PathBuf),
    CopyText(String),
    OpenUrl(String),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where plugins and downloaded programs live.
pub fn local_dir() -> Option<PathBuf> {
    let portable = matches!(crate::settings_file::portable(), crate::settings_file::Portable::On);
    // Tests keep away from the user's plugins as well.
    let test = crate::util::test_sandbox().is_some();
    if test || portable || std::env::var_os("FOLDERFOX_CONFIG_DIR").is_some() {
        crate::util::config_dir()
    } else {
        dirs::data_local_dir().map(|d| d.join("FolderFox"))
    }
}

fn root() -> Option<PathBuf> {
    local_dir().map(|d| d.join("plugins"))
}

/// Files of the plugin itself: lists, tools it downloaded.
fn data_dir(id: &str) -> Option<PathBuf> {
    root().map(|r| r.join("data").join(id))
}

static LIST: Mutex<Option<Arc<Vec<Installed>>>> = Mutex::new(None);
static LIST_GEN: AtomicU64 = AtomicU64::new(1);

/// Monotonic generation counter bumped whenever installed plugins change.
pub fn list_generation() -> u64 {
    LIST_GEN.load(Ordering::Relaxed)
}

/// Restores any `.old-<id>` plugin folder left behind by an interrupted or doubly-failed update.
fn recover_old_plugins(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_prefix(".old-")) else { continue };
        if id.is_empty() || id == "data" {
            continue;
        }
        let home = root.join(id);
        if !home.exists() {
            let _ = std::fs::rename(entry.path(), &home);
        }
    }
}

/// True only for a real (non-symlink) folder carrying `.dev-local` and no
/// official package or signature files.
fn is_dev_local_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
        && std::fs::symlink_metadata(dir.join("plugin.json")).is_ok_and(|m| m.is_file())
        && std::fs::symlink_metadata(dir.join(DEV_LOCAL)).is_ok_and(|m| m.is_file())
        && std::fs::symlink_metadata(dir.join(SIGNATURE)).is_err()
        && std::fs::symlink_metadata(dir.join(PACKAGE)).is_err()
}

fn scan() -> Vec<Installed> {
    let Some(root_dir) = root() else { return Vec::new() };
    recover_old_plugins(&root_dir);
    let Ok(entries) = std::fs::read_dir(&root_dir) else { return Vec::new() };
    let mut out: Vec<Installed> = entries
        .flatten()
        .filter_map(|e| {
            let dir = e.path();
            if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
                return None;
            }
            let manifest_path = dir.join("plugin.json");
            if !std::fs::symlink_metadata(&manifest_path).is_ok_and(|m| m.is_file()) {
                return None;
            }
            let text = crate::util::read_limited(&manifest_path, MAX_LINE as u64).ok()?;
            let manifest = Manifest::parse(std::str::from_utf8(&text).ok()?).ok()?;
            if e.file_name().to_str() != Some(manifest.id.as_str()) {
                return None;
            }
            if is_dev_local_dir(&dir) {
                return Some(Installed { manifest, dir, sound: false, dev_local: true });
            }
            // What it says about itself is taken only from the signed package.
            Some(match check_files(&dir, &crate::updater::plugin_key()) {
                Ok((signed, _)) if signed.id == manifest.id => {
                    Installed { manifest: signed, dir, sound: true, dev_local: false }
                }
                _ => Installed { manifest, dir, sound: false, dev_local: false },
            })
        })
        .collect();
    out.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    out
}

/// The installed plugins. Scans outside the cache lock so concurrent callers
/// do not stall behind zip/signature I/O.
pub fn list() -> Arc<Vec<Installed>> {
    if let Some(cached) = lock(&LIST).clone() {
        return cached;
    }
    let fresh = Arc::new(scan());
    lock(&LIST).get_or_insert_with(|| fresh).clone()
}

fn find(id: &str) -> Option<Installed> {
    list().iter().find(|p| p.manifest.id == id).cloned()
}

fn reload() {
    let fresh = Arc::new(scan());
    *lock(&LIST) = Some(fresh);
    LIST_GEN.fetch_add(1, Ordering::Relaxed);
    crate::cloud_vfs::invalidate_accounts();
}

/// A plugin this FolderFox can talk to.
pub fn fits(m: &Manifest) -> bool {
    m.api == API && crate::plugin_updates::app_is(&m.min_app)
}

/// Values of `fields`: the saved ones, else the defaults.
pub fn filled(fields: &[Field], saved: Option<&Values>) -> Values {
    fields
        .iter()
        .map(|f| (f.id.clone(), saved.and_then(|s| s.get(&f.id)).unwrap_or(&f.default).clone()))
        .collect()
}

// ---- Running ----

struct Track {
    job: Arc<Job>,
    paused: bool,
    cancelled: bool,
    phase: Phase,
    /// Its start has been told.
    told: bool,
}

type Jobs = Arc<Mutex<HashMap<String, Track>>>;

struct Session {
    tx: mpsc::Sender<ToPlugin>,
    sent: Arc<AtomicU64>,
    child: Arc<Mutex<Child>>,
    serial: u64,
}

enum Slot {
    Live(Session),
    /// The old process is being waited for/terminated; no new one may start
    /// until `leave()` has finished.
    Stopping(u64),
}

static SESSIONS: Mutex<BTreeMap<String, Slot>> = Mutex::new(BTreeMap::new());
static SESSION_CHANGE: Condvar = Condvar::new();
static SERIAL: AtomicU64 = AtomicU64::new(1);
static SEARCH_SEQ: AtomicU64 = AtomicU64::new(1);
static SEARCH_WAITERS: Mutex<BTreeMap<(String, u64, u64), mpsc::Sender<Result<Vec<SearchHit>, String>>>> =
    Mutex::new(BTreeMap::new());
struct SearchWork {
    plugin_id: String,
    req_id: u64,
    query: String,
    root: Option<PathBuf>,
    limit: usize,
    timeout: Duration,
    reply: futures::channel::oneshot::Sender<Result<Vec<SearchHit>, String>>,
}
static SEARCH_PENDING: Mutex<Option<SearchWork>> = Mutex::new(None);
static SEARCH_WAKE: Condvar = Condvar::new();
static SEARCH_WORKER: OnceLock<Result<(), String>> = OnceLock::new();
static EVENTS: OnceLock<futures::channel::mpsc::UnboundedSender<Event>> = OnceLock::new();
/// What a plugin is told when it starts; kept in step with the settings.
static SETUP: Mutex<Option<Setup>> = Mutex::new(None);

#[derive(Clone, PartialEq)]
struct Setup {
    language: String,
    prefs: Prefs,
    convert: crate::convert::ConvertConfig,
}

fn quiet(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Waits for a process that was asked to leave, then ends it.
fn leave(child: &mut Child) {
    let until = Instant::now() + LEAVE;
    while Instant::now() < until {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Closes the input of a running plugin and waits for it to leave.
/// The plugin's program runs now: it has work.
pub fn running(id: &str) -> bool {
    lock(&SESSIONS).contains_key(id)
}

fn finish_stopping(id: &str, serial: u64) {
    let mut sessions = lock(&SESSIONS);
    if matches!(sessions.get(id), Some(Slot::Stopping(n)) if *n == serial) {
        sessions.remove(id);
        SESSION_CHANGE.notify_all();
    }
    drop(sessions);
    drop_plugin_waiters(id, serial);
}

/// Moves a live session to `Stopping`; the caller must call `leave()` and
/// then `finish_stopping()`.
fn take_live(id: &str, serial: u64) -> Option<Session> {
    let mut sessions = lock(&SESSIONS);
    if !matches!(sessions.get(id), Some(Slot::Live(s)) if s.serial == serial) {
        return None;
    }
    match sessions.insert(id.to_string(), Slot::Stopping(serial)) {
        Some(Slot::Live(s)) => Some(s),
        _ => None,
    }
}

pub fn stop(id: &str) {
    let (session, serial) = {
        let mut sessions = lock(&SESSIONS);
        loop {
            let serial = match sessions.get(id) {
                Some(Slot::Stopping(_)) => {
                    sessions = SESSION_CHANGE.wait(sessions).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                Some(Slot::Live(s)) => s.serial,
                None => return,
            };
            let previous = sessions.insert(id.to_string(), Slot::Stopping(serial));
            let Some(Slot::Live(session)) = previous else { unreachable!() };
            break (session, serial);
        }
    };
    drop(session.tx);
    leave(&mut lock(&session.child));
    finish_stopping(id, serial);
}

/// Applies the settings: stops what was switched off, tells the others their
/// options, starts those with unfinished work.
pub fn apply_settings(language: &str, prefs: &Prefs, convert: &crate::convert::ConvertConfig) {
    let new = Setup { language: language.to_string(), prefs: prefs.clone(), convert: convert.clone() };
    {
        let mut setup = lock(&SETUP);
        if setup.as_ref() == Some(&new) {
            return;
        }
        *setup = Some(new);
    }
    std::thread::spawn(|| {
        let Some(Setup { prefs, .. }) = lock(&SETUP).clone() else { return };
        for p in list().iter() {
            let id = p.manifest.id.as_str();
            if !prefs.active(id) || !p.usable_for(&prefs) {
                stop(id);
            } else if !tell(id, ToPlugin::Settings { settings: filled(&p.manifest.settings, prefs.values.get(id)) })
                && data_dir(id).is_some_and(|d| d.join(RESUME_FILE).is_file())
            {
                let _ = start(p);
            }
        }
    });
}

/// Sends to a plugin that is running.
fn tell(id: &str, msg: ToPlugin) -> bool {
    tell_with_serial(id, msg, |_| {}).is_some()
}

/// Sends to a live plugin session and invokes `before_send(serial)` while
/// holding `SESSIONS` (before `tx.send`) so waiters are always registered with
/// the exact session `serial` before the reply can arrive.
fn tell_with_serial(id: &str, msg: ToPlugin, before_send: impl FnOnce(u64)) -> Option<u64> {
    let (res, dead) = {
        let mut sessions = lock(&SESSIONS);
        let Some(Slot::Live(s)) = sessions.get(id) else { return None };
        let serial = s.serial;
        before_send(serial);
        s.sent.fetch_add(1, Ordering::SeqCst);
        match s.tx.send(msg) {
            Ok(()) => (Some(serial), None),
            Err(_) => {
                // Broken pipe: move the session to `Stopping` so we still reap
                // `Child` and prevent a second plugin instance from starting early.
                let previous = sessions.insert(id.to_string(), Slot::Stopping(serial));
                let dead = match previous {
                    Some(Slot::Live(session)) => Some((session, serial)),
                    _ => None,
                };
                (None, dead)
            }
        }
    };
    if let Some((session, serial)) = dead {
        drop(session.tx);
        leave(&mut lock(&session.child));
        finish_stopping(id, serial);
    }
    res
}

/// Sends to a plugin, starting it when needed. Not for the UI thread.
/// Gives `msg` to a plugin, starting it when needed. Not for the UI thread.
pub fn send(id: &str, msg: ToPlugin) -> Result<(), String> {
    deliver(id, msg)
}

fn deliver(id: &str, msg: ToPlugin) -> Result<(), String> {
    deliver_with_prefs(id, msg, None)
}

fn deliver_with_prefs(id: &str, msg: ToPlugin, prefs: Option<&Prefs>) -> Result<(), String> {
    deliver_with_serial(id, msg, prefs, |_| {}).map(|_| ())
}

fn deliver_with_serial(
    id: &str,
    msg: ToPlugin,
    prefs: Option<&Prefs>,
    mut before_send: impl FnMut(u64),
) -> Result<u64, String> {
    let plugin = find(id).ok_or_else(|| tr("Плагин не установлен").to_string())?;
    if !prefs_active(prefs, id) {
        return Err(tr("Плагин выключен").into());
    }
    if plugin.dev_local && !dev_local_allowed(prefs) {
        return Err(tr("Локальные плагины выключены в настройках").into());
    }
    if !plugin.sound && !plugin.dev_local {
        return Err(tr("Файлы плагина изменены или не подписаны. Установите его заново.").into());
    }
    if let Some(serial) = tell_with_serial(id, msg.clone(), |s| before_send(s)) {
        return Ok(serial);
    }
    start_with(&plugin, prefs)?;
    tell_with_serial(id, msg, |s| before_send(s)).ok_or_else(|| tr("Плагин не отвечает").into())
}

/// Runs an action; a failure is shown as a message.
pub fn run(id: &str, action: &str, dir: Option<PathBuf>, paths: Vec<PathBuf>, values: Values) {
    let (id, action) = (id.to_string(), action.to_string());
    std::thread::spawn(move || {
        if let Err(e) = deliver(&id, ToPlugin::Run { action, dir, paths, values }) {
            say(&id, trf("Не удалось запустить плагин: {}", &[&crate::i18n::say(&e)]));
        }
    });
}

/// Another program left something for the plugin in its data folder.
pub fn wake(id: &str) {
    if folderfox_plugin::valid_id(id) {
        let id = id.to_string();
        std::thread::spawn(move || deliver(&id, ToPlugin::Wake));
    }
}

/// First active, usable installed plugin that advertises [`Capability::Search`].
pub fn search_plugin_id() -> Option<String> {
    let setup = lock(&SETUP).clone()?;
    list()
        .iter()
        .find(|p| {
            p.usable_for(&setup.prefs)
                && setup.prefs.active(&p.manifest.id)
                && p.manifest.capabilities.contains(&Capability::Search)
        })
        .map(|p| p.manifest.id.clone())
}

fn is_search_plugin_usable(plugin_id: &str) -> Result<(), String> {
    let setup = lock(&SETUP)
        .clone()
        .ok_or_else(|| tr("Плагин умного поиска не установлен или выключен").to_string())?;
    let Some(plugin) = find(plugin_id) else {
        return Err(tr("Плагин не установлен").to_string());
    };
    if !setup.prefs.active(&plugin.manifest.id) || !plugin.usable_for(&setup.prefs) {
        return Err(tr("Плагин выключен").to_string());
    }
    if !plugin.manifest.capabilities.contains(&Capability::Search) {
        return Err(tr("Плагин не поддерживает поиск").to_string());
    }
    Ok(())
}

/// Starts a search against a specific active, usable `Capability::Search` plugin
/// on the single background worker. A newer request supersedes the older
/// pending/running one.
pub fn search_async_with(
    plugin_id: &str,
    query: &str,
    root: Option<PathBuf>,
    limit: usize,
    timeout: Duration,
) -> Result<futures::channel::oneshot::Receiver<Result<Vec<SearchHit>, String>>, String> {
    is_search_plugin_usable(plugin_id)?;
    let started = SEARCH_WORKER.get_or_init(|| {
        std::thread::Builder::new()
            .name("plugin-search".into())
            .spawn(search_worker)
            .map(|_| ())
            .map_err(|e| e.to_string())
    });
    if let Err(e) = started {
        return Err(format!("{}: {e}", tr("Плагин не отвечает")));
    }
    let req_id = SEARCH_SEQ.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = futures::channel::oneshot::channel();
    let work = SearchWork {
        plugin_id: plugin_id.to_string(),
        req_id,
        query: query.to_string(),
        root,
        limit: limit.clamp(1, 200),
        timeout,
        reply: tx,
    };
    let old = lock(&SEARCH_PENDING).replace(work);
    if let Some(old) = old {
        let _ = old.reply.send(Err(tr("поиск прерван").into()));
    }
    SEARCH_WAKE.notify_all();
    Ok(rx)
}

/// Runs a blocking search against a specific active, usable `Capability::Search`
/// plugin. Call off the UI thread.
pub fn search_with(
    plugin_id: &str,
    query: &str,
    root: Option<PathBuf>,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<SearchHit>, String> {
    let rx = search_async_with(plugin_id, query, root, limit, timeout)?;
    match futures::executor::block_on(rx) {
        Ok(res) => res,
        Err(_) => Err(tr("поиск прерван").into()),
    }
}

/// Starts a semantic search on the single background worker. A newer request
/// supersedes the older pending/running one. The result arrives on the
/// returned channel; waiting in a dedicated worker keeps UI callers free.
pub fn search_async(
    query: &str,
    root: Option<PathBuf>,
    limit: usize,
    timeout: Duration,
) -> Result<futures::channel::oneshot::Receiver<Result<Vec<SearchHit>, String>>, String> {
    let Some(plugin_id) = search_plugin_id() else {
        return Err(tr("Плагин умного поиска не установлен или выключен").into());
    };
    search_async_with(&plugin_id, query, root, limit, timeout)
}

/// Runs a blocking semantic search against the active search plugin. Call off the UI thread.
pub fn search(query: &str, root: Option<PathBuf>, limit: usize, timeout: Duration) -> Result<Vec<SearchHit>, String> {
    let rx = search_async(query, root, limit, timeout)?;
    match futures::executor::block_on(rx) {
        Ok(res) => res,
        Err(_) => Err(tr("поиск прерван").into()),
    }
}

fn search_worker() {
    loop {
        let work = {
            let mut pending = lock(&SEARCH_PENDING);
            loop {
                if let Some(work) = pending.take() {
                    break work;
                }
                pending = SEARCH_WAKE.wait(pending).unwrap_or_else(|e| e.into_inner());
            }
        };
        let SearchWork { plugin_id, req_id, query, root, limit, timeout, reply } = work;
        if lock(&SEARCH_PENDING).is_some() {
            let _ = reply.send(Err(tr("поиск прерван").into()));
            continue;
        }
        let (tx, rx) = mpsc::channel();
        let mut registered: Option<(String, u64, u64)> = None;
        let serial = match deliver_with_serial(
            &plugin_id,
            ToPlugin::Search { id: req_id, query, root, limit },
            None,
            |s| {
                if let Some(prev) = registered.take() {
                    lock(&SEARCH_WAITERS).remove(&prev);
                }
                let k = (plugin_id.clone(), s, req_id);
                lock(&SEARCH_WAITERS).insert(k.clone(), tx.clone());
                registered = Some(k);
            },
        ) {
            Ok(serial) => serial,
            Err(e) => {
                if let Some(k) = registered.take() {
                    lock(&SEARCH_WAITERS).remove(&k);
                }
                let _ = reply.send(Err(e));
                continue;
            }
        };
        drop(tx);
        let key = (plugin_id.clone(), serial, req_id);
        let deadline = Instant::now() + timeout;
        let result = loop {
            if lock(&SEARCH_PENDING).is_some() {
                lock(&SEARCH_WAITERS).remove(&key);
                break Err(tr("поиск прерван").into());
            }
            let now = Instant::now();
            if now >= deadline {
                lock(&SEARCH_WAITERS).remove(&key);
                break Err(tr("Превышено время ожидания поиска").into());
            }
            let slice = (deadline - now).min(Duration::from_millis(50));
            match rx.recv_timeout(slice) {
                Ok(res) => break res,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err(tr("Плагин не отвечает").into()),
            }
        };
        let _ = reply.send(result);
    }
}

fn say(id: &str, text: String) {
    let lang = lock(&SETUP).as_ref().map(|s| s.language.clone()).unwrap_or_default();
    let name = find(id).map_or_else(|| id.to_string(), |p| p.manifest.name.get(&lang).to_string());
    if let Some(tx) = EVENTS.get() {
        let _ = tx.unbounded_send(Event::Say(name, text));
    }
}

/// Messages of the plugins, for the UI thread. Taken once.
pub fn events() -> futures::channel::mpsc::UnboundedReceiver<Event> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    let _ = EVENTS.set(tx);
    rx
}

/// Validates `APPIMAGE` like the updater does: children inherit both `APPIMAGE`
/// and `APPDIR` from another AppImage (a terminal, a file manager), so trust
/// the image only when the running program lies inside its `APPDIR` mount and
/// the image itself is a regular full-path file.
fn own_appimage_from(
    exe: &std::path::Path,
    image: Option<PathBuf>,
    mount: Option<PathBuf>,
) -> Option<PathBuf> {
    let image = image.filter(|p| {
        p.is_absolute() && std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file())
    })?;
    let mount = mount.filter(|p| p.parent().is_some())?;
    let real_mount = std::fs::canonicalize(&mount).ok()?;
    let real_exe = std::fs::canonicalize(exe).ok()?;
    real_exe.starts_with(&real_mount).then_some(image)
}

/// The file to start FolderFox with later: inside an AppImage the program
/// itself lies in a folder that goes away.
fn own_program() -> PathBuf {
    let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    if let Some(exe) = &exe
        && let Some(image) = own_appimage_from(exe, env("APPIMAGE"), env("APPDIR"))
    {
        return image;
    }
    exe.unwrap_or_default()
}

fn start(plugin: &Installed) -> Result<(), String> {
    start_with(plugin, None)
}

fn prefs_active(prefs: Option<&Prefs>, id: &str) -> bool {
    match (lock(&SETUP).as_ref(), prefs) {
        (Some(s), Some(p)) => s.prefs.active(id) && p.active(id),
        (Some(s), None) => s.prefs.active(id),
        (None, Some(p)) => p.active(id),
        (None, None) => false,
    }
}

fn dev_local_allowed(prefs: Option<&Prefs>) -> bool {
    match (lock(&SETUP).as_ref(), prefs) {
        (Some(s), Some(p)) => s.prefs.allow_unsigned_local && p.allow_unsigned_local,
        (Some(s), None) => s.prefs.allow_unsigned_local,
        (None, Some(p)) => p.allow_unsigned_local,
        (None, None) => false,
    }
}

fn start_with(plugin: &Installed, prefs_override: Option<&Prefs>) -> Result<(), String> {
    if plugin.sound && plugin.revoked() {
        return Err(tr("Эта версия плагина отозвана; обновите плагин").into());
    }
    if !prefs_active(prefs_override, &plugin.manifest.id) {
        return Err(tr("Плагин выключен").into());
    }
    if plugin.dev_local && !dev_local_allowed(prefs_override) {
        return Err(tr("Локальные плагины выключены в настройках").into());
    }
    if matches!(lock(&SESSIONS).get(&plugin.manifest.id), Some(Slot::Live(_))) {
        return Ok(());
    }
    // File checks read the package and its manifest; keep them outside the
    // shared sessions lock so other plugin operations are not blocked on I/O.
    // `held` keeps the files from being replaced until the program runs.
    let (manifest, held) = if plugin.sound && !plugin.dev_local {
        let (manifest, held) = check_files(&plugin.dir, &crate::updater::plugin_key())?;
        if manifest.id != plugin.manifest.id {
            return Err(format!("unexpected plugin: {}", manifest.id));
        }
        if !fits(&manifest) {
            return Err(tr("Плагин сделан для другой версии FolderFox").into());
        }
        (manifest, held)
    } else if plugin.dev_local && !plugin.sound {
        if !dev_local_allowed(prefs_override) {
            return Err(tr("Локальные плагины выключены в настройках").into());
        }
        if !is_dev_local_dir(&plugin.dir) {
            return Err(tr("Файлы плагина изменены или не подписаны. Установите его заново.").into());
        }
        let text = crate::util::read_limited(&plugin.dir.join("plugin.json"), MAX_LINE as u64)
            .map_err(|e| e.to_string())?;
        let manifest =
            Manifest::parse(std::str::from_utf8(&text).map_err(|e| e.to_string())?)?;
        if manifest.id != plugin.manifest.id {
            return Err(format!("unexpected plugin: {}", manifest.id));
        }
        if !fits(&manifest) {
            return Err(tr("Плагин сделан для другой версии FolderFox").into());
        }
        let program = plugin.dir.join(manifest.program_file());
        if !std::fs::symlink_metadata(&program).is_ok_and(|m| m.is_file()) {
            return Err(tr("Файлы плагина изменены или не подписаны. Установите его заново.").into());
        }
        (manifest, Vec::new())
    } else {
        return Err(tr("Файлы плагина изменены или не подписаны. Установите его заново.").into());
    };
    let m = &manifest;
    let mut sessions = lock(&SESSIONS);
    loop {
        match sessions.get(&plugin.manifest.id) {
            Some(Slot::Live(_)) => return Ok(()),
            Some(Slot::Stopping(_)) => {
                sessions = SESSION_CHANGE.wait(sessions).unwrap_or_else(|e| e.into_inner());
            }
            None => break,
        }
    }
    // The plugin may have been disabled, dev mode turned off or a signed
    // plugin revoked while the files were checked or while we waited for the
    // previous process to stop.
    if (plugin.sound && plugin.revoked())
        || !prefs_active(prefs_override, &m.id)
        || (plugin.dev_local && !dev_local_allowed(prefs_override))
    {
        return Err(tr("Плагин выключен").into());
    }
    let data = data_dir(&m.id).ok_or("no data folder")?;
    std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(plugin.dir.join(m.program_file()));
    cmd.current_dir(&data).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    quiet(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    drop(held);
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        leave(&mut child);
        return Err("no pipes".into());
    };
    let setup = match (lock(&SETUP).clone(), prefs_override) {
        (Some(s), _) => Some(s),
        (None, Some(p)) => {
            Some(Setup { language: "en".into(), prefs: p.clone(), convert: Default::default() })
        }
        (None, None) => None,
    };
    let Some(Setup { language, prefs, convert }) = setup else {
        drop(stdin);
        drop(stdout);
        leave(&mut child);
        return Err("not set up yet".into());
    };
    // Re-check under `SESSIONS` after `spawn()` in case `apply()` disabled the
    // plugin or turned off Developer Mode while `cmd.spawn()` was running; any
    // later `apply()` will block on `SESSIONS` in `stop()` and tear down the
    // inserted `Slot::Live`.
    let allowed_now = prefs.active(&m.id)
        && prefs_override.is_none_or(|p| p.active(&m.id))
        && (!plugin.dev_local
            || (prefs.allow_unsigned_local && prefs_override.is_none_or(|p| p.allow_unsigned_local)));
    if (plugin.sound && plugin.revoked()) || !allowed_now {
        drop(stdin);
        drop(stdout);
        leave(&mut child);
        return Err(tr("Плагин выключен").into());
    }
    let (tx, rx) = mpsc::channel();
    let _ = tx.send(ToPlugin::Hello {
        lang: language,
        data,
        host: own_program(),
        downloads: dirs::download_dir().or_else(dirs::home_dir).unwrap_or_default(),
        settings: filled(&m.settings, prefs.values.get(&m.id)),
        ffmpeg: crate::convert::ffmpeg_path(&convert),
        features: folderfox_plugin::HOST_FEATURES.iter().map(|s| (*s).to_string()).collect(),
    });
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    let (jobs, sent): (Jobs, _) = (Arc::default(), Arc::new(AtomicU64::new(1)));
    let gone = Arc::new(AtomicBool::new(false));
    std::thread::spawn({
        let (jobs, gone, sent) = (jobs.clone(), gone.clone(), sent.clone());
        move || write_loop(stdin, rx, &jobs, &gone, &sent)
    });
    std::thread::spawn({
        let (id, sent, caps, perms) = (
            m.id.clone(),
            sent.clone(),
            m.capabilities.clone(),
            m.permissions.clone(),
        );
        move || {
            read_loop(&id, stdout, &jobs, &sent, serial, &caps, &perms);
            gone.store(true, Ordering::Relaxed);
            drop_plugin_waiters(&id, serial);
            let ended = take_live(&id, serial);
            let was_running = ended.is_some();
            if let Some(s) = ended {
                drop(s.tx);
                leave(&mut lock(&s.child));
                finish_stopping(&id, serial);
            }
            for (_, t) in lock(&jobs).drain() {
                let why = was_running.then(|| tr("плагин неожиданно завершился").to_string());
                crate::ops::finish_plugin_job(&t.job, why);
                crate::download_list::lost(&t.job);
            }
        }
    });
    sessions.insert(m.id.clone(), Slot::Live(Session { tx, sent, child: Arc::new(Mutex::new(child)), serial }));
    Ok(())
}

/// Writes the messages, and the pauses and cancels pressed on the jobs.
fn write_loop(mut to: impl std::io::Write, rx: mpsc::Receiver<ToPlugin>, jobs: &Jobs, gone: &AtomicBool, sent: &AtomicU64) {
    let mut write = |msg: &ToPlugin| {
        let Ok(mut line) = serde_json::to_string(msg) else { return true };
        line.push('\n');
        to.write_all(line.as_bytes()).and_then(|_| to.flush()).is_ok()
    };
    while !gone.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(msg) => {
                if !write(&msg) {
                    return;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        let mut news = Vec::new();
        for (id, t) in lock(jobs).iter_mut() {
            if t.job.cancel.load(Ordering::Relaxed) && !std::mem::replace(&mut t.cancelled, true) {
                news.push(ToPlugin::Cancel { job: id.clone() });
            }
            let paused = t.job.paused.load(Ordering::Relaxed);
            if std::mem::replace(&mut t.paused, paused) != paused {
                news.push(ToPlugin::Pause { job: id.clone(), on: paused });
            }
        }
        sent.fetch_add(news.len() as u64, Ordering::SeqCst);
        if !news.iter().all(&mut write) {
            return;
        }
    }
}

fn plugin_display_name(id: &str) -> String {
    let lang = lock(&SETUP).as_ref().map(|s| s.language.clone()).unwrap_or_else(|| "en".into());
    find(id).map_or_else(|| id.to_string(), |p| p.manifest.name.get(&lang).to_string())
}

fn read_loop(
    id: &str,
    from: impl std::io::Read,
    jobs: &Jobs,
    sent: &AtomicU64,
    serial: u64,
    caps: &[Capability],
    perms: &[Permission],
) {
    let mut from = BufReader::new(from);
    let mut line = Vec::new();
    loop {
        line.clear();
        match from.by_ref().take(MAX_LINE as u64).read_until(b'\n', &mut line) {
            Ok(n) if n > 0 && line.ends_with(b"\n") => {}
            _ => return,
        }
        match serde_json::from_slice(&line) {
            Ok(FromPlugin::Job { job }) => show_job(id, jobs, job),
            Ok(FromPlugin::Say { text }) => say(id, text.chars().take(500).collect()),
            Ok(FromPlugin::Open { path }) => {
                if let Some(tx) = EVENTS.get().filter(|_| path.is_absolute() && path.is_dir()) {
                    let _ = tx.unbounded_send(Event::Open(path));
                }
            }
            Ok(FromPlugin::Refresh { path }) => {
                if safe_refresh_path(&path)
                    && let Some(tx) = EVENTS.get()
                {
                    let _ = tx.unbounded_send(Event::Refresh(path));
                }
            }
            Ok(FromPlugin::CopyText { text }) => {
                if perms.contains(&Permission::Clipboard)
                    && safe_copy_text(&text)
                    && let Some(tx) = EVENTS.get()
                {
                    let _ = tx.unbounded_send(Event::CopyText(text));
                }
            }
            Ok(FromPlugin::OpenUrl { url }) => {
                if is_safe_open_url(&url)
                    && let Some(tx) = EVENTS.get()
                {
                    let _ = tx.unbounded_send(Event::OpenUrl(url));
                }
            }
            Ok(FromPlugin::PreviewResult { id: req_id, title, body, properties, truncated, error }) => {
                if caps.contains(&Capability::Preview)
                    && let Some(tx) = lock(&BRIDGE_WAITERS).remove(&(id.to_string(), serial, req_id))
                {
                    let res = if !error.is_empty() {
                        Err(error)
                    } else {
                        let mut body = body;
                        let capped = body.len() > MAX_PREVIEW_BODY;
                        if capped {
                            let mut end = MAX_PREVIEW_BODY;
                            while end > 0 && !body.is_char_boundary(end) {
                                end -= 1;
                            }
                            body.truncate(end);
                        }
                        let properties = properties.into_iter().take(MAX_PREVIEW_PROPERTIES).collect();
                        Ok(PluginPreview {
                            plugin_name: plugin_display_name(id),
                            title,
                            body,
                            properties,
                            truncated: truncated || capped,
                        })
                    };
                    let _ = tx.send(BridgeReply::Preview(res));
                }
            }
            Ok(FromPlugin::ColumnsResult { id: req_id, rows, error }) => {
                if caps.contains(&Capability::Columns)
                    && let Some(tx) = lock(&BRIDGE_WAITERS).remove(&(id.to_string(), serial, req_id))
                {
                    let res = if error.is_empty() { Ok(rows) } else { Err(error) };
                    let _ = tx.send(BridgeReply::Columns(res));
                }
            }
            Ok(FromPlugin::VfsListResult { id: req_id, entries, error }) => {
                if caps.contains(&Capability::Vfs)
                    && perms.contains(&Permission::Vfs)
                    && let Some(tx) = lock(&BRIDGE_WAITERS).remove(&(id.to_string(), serial, req_id))
                {
                    let res = if error.is_empty() { Ok(entries) } else { Err(error) };
                    let _ = tx.send(BridgeReply::VfsList(res));
                }
            }
            Ok(FromPlugin::VfsOpResult { id: req_id, ok, error }) => {
                if caps.contains(&Capability::Vfs)
                    && perms.contains(&Permission::Vfs)
                    && let Some(tx) = lock(&BRIDGE_WAITERS).remove(&(id.to_string(), serial, req_id))
                {
                    let res = if ok && error.is_empty() {
                        Ok(())
                    } else if error.is_empty() {
                        Err(tr("Плагин не выполнил операцию").to_string())
                    } else {
                        Err(error)
                    };
                    let _ = tx.send(BridgeReply::VfsOp(res));
                }
            }
            Ok(FromPlugin::Idle { seen }) => {
                let ended = {
                    let mut sessions = lock(&SESSIONS);
                    let idle = matches!(sessions.get(id), Some(Slot::Live(s)) if s.serial == serial)
                        && seen == sent.load(Ordering::SeqCst);
                    if idle {
                        match sessions.insert(id.to_string(), Slot::Stopping(serial)) {
                            Some(Slot::Live(s)) => Some(s),
                            _ => None,
                        }
                    } else {
                        None
                    }
                };
                if let Some(s) = ended {
                    drop(s.tx);
                    leave(&mut lock(&s.child));
                    finish_stopping(id, serial);
                    return;
                }
            }
            Ok(FromPlugin::SearchResults { id: req_id, items, error }) => {
                if caps.contains(&Capability::Search)
                    && let Some(tx) = lock(&SEARCH_WAITERS).remove(&(id.to_string(), serial, req_id))
                {
                    let res = if error.is_empty() { Ok(items) } else { Err(error) };
                    let _ = tx.send(res);
                }
            }
            Err(err) => {
                eprintln!("[folderfox-plugin] ignoring unrecognized message from {id}: {err}");
            }
        }
    }
}

/// Puts the state a plugin reports on the job of the operations list.
fn show_job(plugin: &str, jobs: &Jobs, state: folderfox_plugin::Job) {
    let mut jobs = lock(jobs);
    if !jobs.contains_key(&state.id) {
        // A plugin has no say over how much the list can take.
        if state.phase.is_over() && state.error.is_empty() || jobs.len() >= MAX_JOBS {
            return;
        }
        let job = crate::ops::plugin_job(state.dest.clone());
        let t = Track { job, paused: false, cancelled: false, phase: Phase::Running, told: false };
        jobs.insert(state.id.clone(), t);
    }
    let Some(t) = jobs.get_mut(&state.id) else { return };
    let short = |s: &str| s.chars().take(300).collect::<String>();
    *lock(&t.job.title) = short(&state.title);
    *lock(&t.job.current) = short(&state.note);
    t.job.done_bytes.store(state.done, Ordering::Relaxed);
    t.job.total_bytes.store(state.total, Ordering::Relaxed);
    t.job.queued.store(state.phase == Phase::Queued, Ordering::Relaxed);
    let (was, now) = (t.phase == Phase::Paused, state.phase == Phase::Paused);
    if was != now {
        t.paused = now;
        t.job.paused.store(now, Ordering::Relaxed);
    }
    t.phase = state.phase;
    crate::download_list::update(plugin, &state, &t.job);
    let tell = |what| {
        use crate::downloads::{Note, tell};
        tell(Note { id: state.id.clone(), title: short(&state.title), dest: state.dest.clone(), what });
    };
    if state.phase == Phase::Running && !std::mem::replace(&mut t.told, true) && state.done == 0 {
        tell(crate::downloads::What::Started);
    }
    if state.phase.is_over() {
        if state.phase == Phase::Cancelled {
            t.job.cancel.store(true, Ordering::Relaxed);
        }
        // The job was made before the plugin knew the folder.
        *lock(&t.job.current) = crate::fs::display_name(&state.dest);
        let error = (state.phase == Phase::Failed)
            .then(|| if state.error.is_empty() { tr("ошибка").to_string() } else { short(&state.error) });
        match (&error, state.phase) {
            (Some(e), _) => tell(crate::downloads::What::Failed(e.clone())),
            (None, Phase::Done) => tell(crate::downloads::What::Done),
            _ => {}
        }
        crate::ops::finish_plugin_job(&t.job, error);
        jobs.remove(&state.id);
    }
}

#[cfg(test)]
#[path = "plugins_tests.rs"]
pub(crate) mod tests;

#[path = "plugins_bridge.rs"]
mod bridge;
#[path = "plugins_install.rs"]
mod install;
#[path = "plugins_vfs.rs"]
mod vfs;
pub use bridge::*;
pub use install::*;
pub use vfs::Vfs;
