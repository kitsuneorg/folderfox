//! Plugins: separate programs FolderFox starts when one of their actions is
//! used. This file has the installed list, installing and removing, and the
//! running processes; the words exchanged are in `crates/folderfox-plugin`,
//! the dialogs and the settings page in `plugins_ui`.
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
use serde::{Deserialize, Serialize};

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

/// Saved in the general settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub on: bool,
    /// Installed plugins that are switched off.
    pub off: BTreeSet<String>,
    /// Options by plugin.
    pub values: BTreeMap<String, Values>,
    /// New versions are installed when the plugin has nothing to do.
    pub auto_update: bool,
    /// Developer Mode: allows installing and running unsigned local plugins.
    #[serde(default)]
    pub allow_unsigned_local: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            on: true,
            off: BTreeSet::new(),
            values: BTreeMap::new(),
            auto_update: true,
            allow_unsigned_local: false,
        }
    }
}

impl Prefs {
    pub fn active(&self, id: &str) -> bool {
        self.on && !self.off.contains(id)
    }
}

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
    if portable || std::env::var_os("FOLDERFOX_CONFIG_DIR").is_some() {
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

// ---- Packages ----

/// How FolderFox 0.3.2 and older named the plugin in its own release:
/// `folderfox-v0.2.0-plugin-downloader-windows-x64.zip`. Installed ones are
/// still run.
fn old_asset(id: &str, version: &str) -> String {
    let os = if cfg!(windows) { "windows" } else { "linux" };
    format!("folderfox-v{version}-plugin-{id}-{os}-x64.zip")
}

/// Installs the newest version of a plugin of the catalogue: from the
/// `plugins` folder next to the program when a package is there (test
/// builds), else the one the list of plugins names.
pub fn install_offer(id: &str, mirror: &str) -> Result<(), String> {
    if let Some(p) = beside(id) {
        let (zip, sig) = read_package(&p)?;
        return install(&zip, &sig, Some(id));
    }
    let index = crate::plugin_updates::fetch(mirror)
        .map_err(|e| trf("Не удалось получить список плагинов: {}", &[&e]))?;
    let release = index.pick(id).ok_or_else(|| tr("Для этой версии FolderFox нет подходящей версии плагина. Обновите FolderFox.").to_string())?;
    let url = crate::plugin_updates::package_url(id, &release.version);
    let (zip, sig) = crate::updater::download_pair(mirror, &url, MAX_PACKAGE)?;
    install(&zip, &sig, Some(id))
}

/// A package of `id` in the `plugins` folder next to the program.
fn beside(id: &str) -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.join("plugins");
    let start = format!("folderfox-plugin-{id}-v");
    let end = crate::plugin_updates::asset(id, "").split_off(start.len());
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&start) && n.ends_with(&end)))
        .max()
}

/// Installs a package the user picked. It needs our signature like any other.
pub fn install_file(path: &Path) -> Result<(), String> {
    let (zip, sig) = read_package(path)?;
    install(&zip, &sig, None)
}

/// A package on disk and the signature next to it (`<package>.minisig`).
fn read_package(path: &Path) -> Result<(Vec<u8>, String), String> {
    let mut sig = path.as_os_str().to_owned();
    sig.push(".minisig");
    let sig = crate::util::read_limited(Path::new(&sig), 16 * 1024)
        .map_err(|_| tr("Рядом с плагином нет файла подписи (.minisig). Без неё плагин не ставится.").to_string())?;
    Ok((crate::util::read_limited(path, MAX_PACKAGE)?, String::from_utf8_lossy(&sig).into_owned()))
}

struct Package {
    manifest: Manifest,
    files: Vec<(String, Vec<u8>)>,
}

/// Checks the signature and reads the package. Nothing of it is looked at
/// before the signature is known to be ours.
fn open_package(zip: &[u8], sig: &str, key: &str) -> Result<Package, String> {
    let comment = crate::updater::signed_text(zip, sig, key)
        .map_err(|e| trf("Подпись плагина не подходит, он не установлен: {}", &[&e]))?;
    let files = unpack(zip)?;
    let manifest = files.iter().find(|(n, _)| n == "plugin.json").ok_or("no plugin.json in the package")?;
    let manifest = Manifest::parse(std::str::from_utf8(&manifest.1).map_err(|e| e.to_string())?)?;
    // Another file of a release, renamed, is not a plugin; nor is another
    // plugin or version under this name.
    let (id, version) = (&manifest.id, &manifest.version);
    let signed = match comment.split(' ').collect::<Vec<_>>()[..] {
        ["folderfox-plugin", i, v, name] => i == id && v == version && name == crate::plugin_updates::asset(id, v),
        ["folderfox", v, name] => v == version && name == old_asset(id, v),
        _ => false,
    };
    if !signed {
        return Err(trf("Подпись сделана для другого файла: {}", &[&comment]));
    }
    let program = manifest.program_file();
    if !files.iter().any(|(n, _)| *n == program) {
        return Err(format!("{program} is not in the package"));
    }
    Ok(Package { manifest, files })
}

/// Opens a file so that, on Windows, nobody can change or replace it while
/// the handle lives.
fn open_held(path: &Path) -> std::io::Result<std::fs::File> {
    let mut how = std::fs::OpenOptions::new();
    how.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        how.share_mode(1); // FILE_SHARE_READ
    }
    // Another program may be reading or scanning a fresh file.
    for _ in 0..10 {
        match how.open(path) {
            Err(e) if cfg!(windows) && e.raw_os_error() == Some(32) => std::thread::sleep(Duration::from_millis(100)),
            result => return result,
        }
    }
    how.open(path)
}

/// Compares the folder of a plugin with its signed package: the same files
/// with the same contents and nothing else (a library next to the program
/// would be loaded by it). Keep the handles until the program has started.
fn check_files(dir: &Path, key: &str) -> Result<(Manifest, Vec<std::fs::File>), String> {
    let changed = || tr("Файлы плагина изменены или не подписаны. Установите его заново.").to_string();
    let plain = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    let real_dir = std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir());
    if !real_dir || !plain(&dir.join(PACKAGE)) || !plain(&dir.join(SIGNATURE)) {
        return Err(changed());
    }
    let zip = crate::util::read_limited(&dir.join(PACKAGE), MAX_PACKAGE)?;
    let sig = crate::util::read_limited(&dir.join(SIGNATURE), 16 * 1024)?;
    let package = open_package(&zip, &String::from_utf8_lossy(&sig), key).map_err(|_| changed())?;
    let mut held = Vec::new();
    for (name, data) in &package.files {
        let path = dir.join(name);
        if !plain(&path) {
            return Err(changed());
        }
        let file = open_held(&path).map_err(|e| e.to_string())?;
        let mut now = Vec::with_capacity(data.len() + 1);
        (&file).take(data.len() as u64 + 1).read_to_end(&mut now).map_err(|e| e.to_string())?;
        if now != *data {
            return Err(changed());
        }
        held.push(file);
    }
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let name = entry.map_err(|e| e.to_string())?.file_name();
        if name != PACKAGE && name != SIGNATURE && !package.files.iter().any(|(n, _)| name == n.as_str()) {
            return Err(changed());
        }
    }
    Ok((package.manifest, held))
}

/// Reads the files of a package. They all lie at its top.
fn unpack(zip: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut arc = zip::ZipArchive::new(std::io::Cursor::new(zip)).map_err(|e| e.to_string())?;
    if arc.len() > MAX_FILES {
        return Err("too many files in the package".into());
    }
    let mut left = MAX_UNPACKED;
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    for i in 0..arc.len() {
        let f = arc.by_index(i).map_err(|e| e.to_string())?;
        let name = f.name().map_err(|e| e.to_string())?.into_owned();
        if !f.is_file() || !folderfox_plugin::plain_name(&name) {
            return Err(format!("unexpected entry in the package: {name}"));
        }
        if out.iter().any(|(n, _)| n.eq_ignore_ascii_case(&name)) {
            return Err(format!("duplicate {name} in the package"));
        }
        let mut data = Vec::new();
        f.take(left + 1).read_to_end(&mut data).map_err(|e| e.to_string())?;
        left = left.checked_sub(data.len() as u64).ok_or("the package is too large")?;
        out.push((name, data));
    }
    Ok(out)
}

fn install(zip: &[u8], sig: &str, expected: Option<&str>) -> Result<(), String> {
    let root = root().ok_or("no folder for plugins")?;
    let package = open_package(zip, sig, &crate::updater::plugin_key())?;
    // An old package with a known hole has a good signature too.
    let index = crate::plugin_updates::cached();
    if index.is_some_and(|i| i.revoked(&package.manifest.id, &package.manifest.version)) {
        return Err(tr("Эта версия плагина небезопасна и отозвана. Установите новую.").into());
    }
    let id = install_into(&root, &package, zip, sig, expected)?;
    crate::report::note(format!("plugin {id} installed"));
    reload();
    Ok(())
}

fn install_into(
    root: &Path,
    package: &Package,
    zip: &[u8],
    sig: &str,
    expected: Option<&str>,
) -> Result<String, String> {
    let Package { manifest, files } = package;
    if !fits(manifest) {
        return Err(if manifest.api == API && !manifest.min_app.is_empty() {
            trf("Плагину нужна FolderFox {} или новее.", &[&manifest.min_app])
        } else {
            tr("Плагин сделан для другой версии FolderFox").into()
        });
    }
    if expected.is_some_and(|id| id != manifest.id) || manifest.id == "data" {
        return Err(format!("unexpected plugin: {}", manifest.id));
    }
    let io = |e: std::io::Error| e.to_string();
    let (fresh, old) = (root.join(format!(".new-{}", manifest.id)), root.join(format!(".old-{}", manifest.id)));
    let home = root.join(&manifest.id);
    if old.exists() && !home.exists() {
        let _ = std::fs::rename(&old, &home);
    }
    if fresh.exists() {
        std::fs::remove_dir_all(&fresh).map_err(io)?;
    }
    if old.exists() && home.exists() {
        std::fs::remove_dir_all(&old).map_err(io)?;
    }
    let mut keep_old_backup = false;
    let made = (|| {
        std::fs::create_dir_all(&fresh).map_err(io)?;
        std::fs::write(fresh.join(PACKAGE), zip).map_err(io)?;
        std::fs::write(fresh.join(SIGNATURE), sig).map_err(io)?;
        for (name, data) in files {
            let path = fresh.join(name);
            std::fs::write(&path, data).map_err(io)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = if *name == manifest.program_file() { 0o755 } else { 0o644 };
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).map_err(io)?;
            }
        }
        stop(&manifest.id);
        let had_old = home.exists();
        if had_old {
            std::fs::rename(&home, &old).map_err(io)?;
        }
        if let Err(e) = std::fs::rename(&fresh, &home) {
            if had_old
                && let Err(rb_err) = std::fs::rename(&old, &home)
            {
                keep_old_backup = true;
                return Err(format!("{e}; {rb_err}"));
            }
            return Err(e.to_string());
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&fresh);
    if !keep_old_backup && (made.is_ok() || home.exists()) {
        let _ = std::fs::remove_dir_all(&old);
    }
    made.map(|_| manifest.id.clone())
}

/// Reads the files of a local plugin source: a folder with `plugin.json` and
/// the program, or an unsigned `.zip` with the same layout. Never accepts
/// traversal, absolute paths, symlinks or oversized contents.
fn read_dev_local_files(source: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let meta = std::fs::symlink_metadata(source).map_err(|e| e.to_string())?;
    if meta.is_dir() {
        let mut out: Vec<(String, Vec<u8>)> = Vec::new();
        let mut left = MAX_UNPACKED;
        for entry in std::fs::read_dir(source).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "unexpected entry in the plugin folder".to_string())?;
            if !folderfox_plugin::plain_name(&name) {
                return Err(format!("unexpected entry in the plugin folder: {name}"));
            }
            if out.len() >= MAX_FILES {
                return Err("too many files in the plugin folder".into());
            }
            if out.iter().any(|(n, _)| n.eq_ignore_ascii_case(&name)) {
                return Err(format!("duplicate {name} in the plugin folder"));
            }
            let path = entry.path();
            let kind = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            if !kind.is_file() {
                return Err(format!("unexpected entry in the plugin folder: {name}"));
            }
            if kind.len() > left {
                return Err("the plugin folder is too large".into());
            }
            let data = crate::util::read_limited(&path, left)?;
            left = left.checked_sub(data.len() as u64).ok_or("the plugin folder is too large")?;
            out.push((name, data));
        }
        return Ok(out);
    }
    if !meta.is_file() {
        return Err("the local plugin is neither a folder nor a zip archive".into());
    }
    let zip = crate::util::read_limited(source, MAX_PACKAGE)?;
    unpack(&zip)
}

/// Reads, parses and validates a local plugin source without installing it.
fn read_dev_local_package(source: &Path) -> Result<(Manifest, Vec<(String, Vec<u8>)>), String> {
    let files = read_dev_local_files(source)?;
    let manifest_bytes = files
        .iter()
        .find(|(n, _)| n == "plugin.json")
        .ok_or_else(|| "no plugin.json in the local plugin".to_string())?;
    if manifest_bytes.1.len() > MAX_LINE {
        return Err("plugin.json is too large".into());
    }
    let manifest =
        Manifest::parse(std::str::from_utf8(&manifest_bytes.1).map_err(|e| e.to_string())?)?;
    let program = manifest.program_file();
    if !files.iter().any(|(n, _)| *n == program) {
        return Err(format!("{program} is not in the local plugin"));
    }
    if manifest.id == "data" {
        return Err(format!("unexpected plugin: {}", manifest.id));
    }
    if !fits(&manifest) {
        return Err(if manifest.api == API && !manifest.min_app.is_empty() {
            trf("Плагину нужна FolderFox {} или новее.", &[&manifest.min_app])
        } else {
            tr("Плагин сделан для другой версии FolderFox").into()
        });
    }
    Ok((manifest, files))
}

/// Validated in-memory snapshot of an unsigned local plugin package, used so
/// the exact bytes/permissions confirmed in the UI are installed without TOCTOU.
pub struct DevLocalPackage {
    pub manifest: Manifest,
    files: Vec<(String, Vec<u8>)>,
}

/// Reads and validates a local plugin source into memory for confirmation and install.
pub fn read_dev_local_staged(source: &Path) -> Result<DevLocalPackage, String> {
    let (manifest, files) = read_dev_local_package(source)?;
    Ok(DevLocalPackage { manifest, files })
}

fn install_dev_local_files_into(
    root: &Path,
    manifest: &Manifest,
    files: &[(String, Vec<u8>)],
) -> Result<(), String> {
    let program = manifest.program_file();
    let home = root.join(&manifest.id);
    let signed_plugin = || {
        std::fs::symlink_metadata(home.join(SIGNATURE)).is_ok()
            || std::fs::symlink_metadata(home.join(PACKAGE)).is_ok()
    };
    if signed_plugin() {
        return Err(tr("Официальный подписанный плагин нельзя заменить неподписанным локальным").into());
    }
    let io = |e: std::io::Error| e.to_string();
    let (fresh, old) = (root.join(format!(".new-{}", manifest.id)), root.join(format!(".old-{}", manifest.id)));
    if old.exists() && !home.exists() {
        let _ = std::fs::rename(&old, &home);
    }
    if fresh.exists() {
        std::fs::remove_dir_all(&fresh).map_err(io)?;
    }
    if old.exists() && home.exists() {
        std::fs::remove_dir_all(&old).map_err(io)?;
    }
    let mut keep_old_backup = false;
    let made = (|| {
        std::fs::create_dir_all(&fresh).map_err(io)?;
        for (name, data) in files {
            let path = fresh.join(name);
            std::fs::write(&path, data).map_err(io)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = if *name == program { 0o755 } else { 0o644 };
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).map_err(io)?;
            }
        }
        std::fs::write(fresh.join(DEV_LOCAL), b"").map_err(io)?;
        if signed_plugin() {
            return Err(tr("Официальный подписанный плагин нельзя заменить неподписанным локальным").into());
        }
        stop(&manifest.id);
        let had_old = home.exists();
        if had_old {
            std::fs::rename(&home, &old).map_err(io)?;
        }
        if let Err(e) = std::fs::rename(&fresh, &home) {
            if had_old
                && let Err(rb_err) = std::fs::rename(&old, &home)
            {
                keep_old_backup = true;
                return Err(format!("{e}; {rb_err}"));
            }
            return Err(e.to_string());
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&fresh);
    if !keep_old_backup && (made.is_ok() || home.exists()) {
        let _ = std::fs::remove_dir_all(&old);
    }
    made
}

/// Installs an unsigned local plugin into `root/<id>` and writes `.dev-local`.
/// Refuses to replace an already-installed signed plugin (`.package.minisig` / `.package.zip`).
#[cfg(test)]
pub fn install_dev_local_into(root: &Path, source: &Path) -> Result<Manifest, String> {
    let (manifest, files) = read_dev_local_package(source)?;
    install_dev_local_files_into(root, &manifest, &files)?;
    Ok(manifest)
}

/// Installs a previously staged local plugin snapshot in Developer Mode.
pub fn install_dev_local_staged(pkg: &DevLocalPackage) -> Result<Manifest, String> {
    if !dev_local_allowed(None) {
        return Err(tr("Локальные плагины выключены в настройках").into());
    }
    let root = root().ok_or("no folder for plugins")?;
    install_dev_local_files_into(&root, &pkg.manifest, &pkg.files)?;
    crate::report::note(format!("plugin {} installed (dev local)", pkg.manifest.id));
    reload();
    Ok(pkg.manifest.clone())
}

/// Removes a plugin with its own files. What it downloaded for the user stays.
pub fn remove(id: &str) -> Result<(), String> {
    let plugin = find(id).ok_or("no such plugin")?;
    stop(id);
    // Lets the plugin undo what it did outside its folder (browser link).
    if let Ok((manifest, _held)) = check_files(&plugin.dir, &crate::updater::plugin_key()) {
        let program = plugin.dir.join(manifest.program_file());
        let mut cmd = Command::new(&program);
        cmd.arg("--uninstall").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        quiet(&mut cmd);
        if let Ok(mut child) = cmd.spawn() {
            leave(&mut child);
        }
    }
    // Renamed first: a plugin a browser still runs stays whole then.
    let gone = plugin.dir.with_file_name(format!(".old-{id}"));
    let _ = std::fs::remove_dir_all(&gone);
    std::fs::rename(&plugin.dir, &gone)
        .map_err(|e| trf("Плагин занят, закройте браузер и повторите: {}", &[&e]))?;
    let _ = std::fs::remove_dir_all(&gone);
    if let Some(data) = data_dir(id) {
        let _ = std::fs::remove_dir_all(data);
    }
    crate::report::note(format!("plugin {id} removed"));
    reload();
    Ok(())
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
pub fn apply(g: &crate::settings::General) {
    let new = Setup { language: g.language.clone(), prefs: g.plugins.clone(), convert: g.convert.clone() };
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
    let sessions = lock(&SESSIONS);
    let Some(Slot::Live(s)) = sessions.get(id) else { return None };
    let serial = s.serial;
    before_send(serial);
    s.sent.fetch_add(1, Ordering::SeqCst);
    s.tx.send(msg).ok().map(|()| serial)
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
        plugin_id,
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

// ---- Runtime bridges (preview, columns, virtual file systems) ----

/// A preview rendered by a plugin with [`Capability::Preview`].
#[derive(Clone, Debug)]
pub struct PluginPreview {
    pub plugin_name: String,
    pub title: String,
    pub body: String,
    pub properties: Vec<(String, String)>,
    pub truncated: bool,
}

enum BridgeReply {
    Preview(Result<PluginPreview, String>),
    Columns(Result<BTreeMap<String, BTreeMap<String, String>>, String>),
    VfsList(Result<Vec<VfsEntry>, String>),
    VfsOp(Result<(), String>),
}

static BRIDGE_SEQ: AtomicU64 = AtomicU64::new(1);
static BRIDGE_WAITERS: Mutex<BTreeMap<(String, u64, u64), mpsc::Sender<BridgeReply>>> =
    Mutex::new(BTreeMap::new());

fn drop_plugin_waiters(plugin_id: &str, serial: u64) {
    lock(&BRIDGE_WAITERS).retain(|(pid, s, _), _| !(pid == plugin_id && *s == serial));
    lock(&SEARCH_WAITERS).retain(|(pid, s, _), _| !(pid == plugin_id && *s == serial));
}

fn next_bridge_id() -> u64 {
    BRIDGE_SEQ.fetch_add(1, Ordering::Relaxed)
}

fn call_bridge<T>(
    plugin_id: &str,
    req_id: u64,
    msg: ToPlugin,
    timeout: Duration,
    prefs: &Prefs,
    map: impl FnOnce(BridgeReply) -> Result<T, String>,
) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    let mut registered: Option<(String, u64, u64)> = None;
    let serial = match deliver_with_serial(plugin_id, msg, Some(prefs), |s| {
        if let Some(prev) = registered.take() {
            lock(&BRIDGE_WAITERS).remove(&prev);
        }
        let k = (plugin_id.to_string(), s, req_id);
        lock(&BRIDGE_WAITERS).insert(k.clone(), tx.clone());
        registered = Some(k);
    }) {
        Ok(serial) => serial,
        Err(e) => {
            if let Some(k) = registered.take() {
                lock(&BRIDGE_WAITERS).remove(&k);
            }
            return Err(e);
        }
    };
    drop(tx);
    let key = (plugin_id.to_string(), serial, req_id);
    let deadline = Instant::now() + timeout;
    loop {
        let now = Instant::now();
        if now >= deadline {
            lock(&BRIDGE_WAITERS).remove(&key);
            return Err(tr("Плагин не отвечает").into());
        }
        let slice = (deadline - now).min(Duration::from_millis(50));
        match rx.recv_timeout(slice) {
            Ok(reply) => return map(reply),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                lock(&BRIDGE_WAITERS).remove(&key);
                return Err(tr("Плагин не отвечает").into());
            }
        }
    }
}

fn capability_plugin(id: &str, prefs: &Prefs, capability: Capability) -> Result<Installed, String> {
    let plugin = find(id).ok_or_else(|| tr("Плагин не установлен").to_string())?;
    if !prefs_active(Some(prefs), id) {
        return Err(tr("Плагин выключен").into());
    }
    if plugin.dev_local && !dev_local_allowed(Some(prefs)) {
        return Err(tr("Локальные плагины выключены в настройках").into());
    }
    if !plugin.usable_for(prefs) {
        return Err(tr("Плагин не может быть запущен").into());
    }
    if !plugin.manifest.capabilities.contains(&capability) {
        return Err(tr("Плагин не поддерживает эту возможность").into());
    }
    if capability == Capability::Vfs && !plugin.manifest.permissions.contains(&Permission::Vfs) {
        return Err(tr("Плагин не поддерживает эту возможность").into());
    }
    Ok(plugin)
}

fn expect_vfs_list(reply: BridgeReply) -> Result<Vec<VfsEntry>, String> {
    match reply {
        BridgeReply::VfsList(res) => res,
        _ => Err(tr("Плагин не отвечает").into()),
    }
}

fn expect_vfs_op(reply: BridgeReply) -> Result<(), String> {
    match reply {
        BridgeReply::VfsOp(res) => res,
        _ => Err(tr("Плагин не отвечает").into()),
    }
}

/// Normalizes and validates a VFS remote path component-by-component.
/// Rejects NUL, control characters, backslashes, `.`, `..`, empty interior
/// segments (`a//b`), and rejects the root path when `allow_root == false`.
pub(crate) fn normalize_remote_path(path: &str, allow_root: bool) -> Result<String, String> {
    if path.contains('\0') || path.contains('\\') || path.chars().any(char::is_control) {
        return Err(tr("Недопустимый путь").into());
    }
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return if allow_root {
            Ok(String::new())
        } else {
            Err(tr("Недопустимый путь").into())
        };
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if !valid_remote_name(seg) {
            return Err(tr("Недопустимый путь").into());
        }
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

fn valid_remote_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains('\0')
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
}

/// Text the host accepts from [`FromPlugin::CopyText`].
fn safe_copy_text(text: &str) -> bool {
    text.len() <= MAX_COPY_TEXT && !text.contains('\0')
}

/// Path the host accepts from [`FromPlugin::Refresh`].
fn safe_refresh_path(path: &Path) -> bool {
    let raw = path.as_os_str();
    if raw.is_empty() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        if raw.as_bytes().contains(&0) {
            return false;
        }
    }
    #[cfg(not(unix))]
    {
        if raw.to_string_lossy().contains('\0') {
            return false;
        }
    }
    true
}

/// Only `https://` URLs with a valid non-empty host, no userinfo (`@`), and
/// no whitespace, control, or shell/HTML metacharacters may be opened.
pub fn is_safe_open_url(url: &str) -> bool {
    if url.len() > MAX_OPEN_URL {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if url
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '<' | '>' | '`' | '\\'))
    {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ip, tail)) = after_open.split_once(']') else {
            return false;
        };
        if ip.is_empty() || !ip.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.') {
            return false;
        }
        let port = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return false;
        };
        (ip, port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if let Some(p) = port {
        if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    if !authority.starts_with('[')
        && !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return false;
    }
    true
}

fn preview_plugin_for(path: &Path, prefs: &Prefs) -> Option<Installed> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    list()
        .iter()
        .find(|p| {
            p.usable_for(prefs)
                && prefs.active(&p.manifest.id)
                && p.manifest.capabilities.contains(&Capability::Preview)
                && (p.manifest.preview_ext.is_empty()
                    || ext.as_deref().is_some_and(|ext| {
                        p.manifest.preview_ext.iter().any(|e| e.eq_ignore_ascii_case(ext))
                    }))
        })
        .cloned()
}

/// Whether an active usable plugin provides a preview for `path`.
pub fn has_preview_plugin_for(path: &Path, prefs: &Prefs) -> bool {
    preview_plugin_for(path, prefs).is_some()
}

/// Requests a preview from the first matching preview plugin (5 s timeout).
pub fn request_preview(path: &Path, max_bytes: usize, prefs: &Prefs) -> Option<Result<PluginPreview, String>> {
    let plugin = preview_plugin_for(path, prefs)?;
    let plugin_id = plugin.manifest.id;
    let req_id = next_bridge_id();
    let res = call_bridge(
        &plugin_id,
        req_id,
        ToPlugin::Preview { id: req_id, path: path.to_path_buf(), max_bytes },
        Duration::from_secs(5),
        prefs,
        |reply| match reply {
            BridgeReply::Preview(res) => res,
            _ => Err(tr("Плагин не отвечает").into()),
        },
    );
    Some(res)
}

/// Active usable plugins that declare [`Capability::Columns`] with at least one column.
pub fn column_plugins(prefs: &Prefs) -> Vec<Installed> {
    list()
        .iter()
        .filter(|p| {
            p.usable_for(prefs)
                && prefs.active(&p.manifest.id)
                && p.manifest.capabilities.contains(&Capability::Columns)
                && !p.manifest.columns.is_empty()
        })
        .cloned()
        .collect()
}

/// Extra columns for local `paths` from active usable `Capability::Columns`
/// plugins whose columns are selected in `wanted_canonicals`, keyed by
/// canonical `"plugin:<plugin-id>:<column-id>"`.
pub fn request_columns(
    paths: &[PathBuf],
    wanted_canonicals: &[String],
    prefs: &Prefs,
) -> HashMap<PathBuf, Vec<(String, String)>> {
    let mut out: HashMap<PathBuf, Vec<(String, String)>> = HashMap::new();
    let local_paths: Vec<PathBuf> = paths
        .iter()
        .filter(|p| matches!(crate::location::Location::parse(p), crate::location::Location::Local(_)))
        .cloned()
        .collect();
    if local_paths.is_empty() || wanted_canonicals.is_empty() {
        return out;
    }
    let wanted: BTreeSet<&str> = wanted_canonicals.iter().map(String::as_str).collect();
    let plugins = column_plugins(prefs);
    for plugin in plugins {
        let mut seen_cols: BTreeSet<&str> = BTreeSet::new();
        let unique_cols: Vec<&folderfox_plugin::ColumnDef> = plugin
            .manifest
            .columns
            .iter()
            .filter(|c| {
                let canon = format!("plugin:{}:{}", plugin.manifest.id, c.id);
                wanted.contains(canon.as_str()) && seen_cols.insert(c.id.as_str())
            })
            .collect();
        if unique_cols.is_empty() {
            continue;
        }
        let matching_paths: Vec<PathBuf> = local_paths
            .iter()
            .filter(|p| {
                let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
                unique_cols.iter().any(|c| {
                    c.ext.is_empty()
                        || ext.as_deref().is_some_and(|e| c.ext.iter().any(|x| x.eq_ignore_ascii_case(e)))
                })
            })
            .cloned()
            .collect();
        if matching_paths.is_empty() {
            continue;
        }
        let col_ids: Vec<String> = unique_cols.iter().map(|c| c.id.clone()).collect();
        let req_id = next_bridge_id();
        let rows = match call_bridge(
            &plugin.manifest.id,
            req_id,
            ToPlugin::Columns { id: req_id, paths: matching_paths.clone(), columns: col_ids },
            Duration::from_secs(3),
            prefs,
            |reply| match reply {
                BridgeReply::Columns(res) => res,
                _ => Err(tr("Плагин не отвечает").into()),
            },
        ) {
            Ok(rows) => rows,
            Err(_) => continue,
        };
        for path in &matching_paths {
            let key = path.to_string_lossy();
            let Some(row) = rows.get(key.as_ref()) else { continue };
            let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
            let mut pairs: Vec<(String, String)> = Vec::new();
            for col in &unique_cols {
                let ext_ok = col.ext.is_empty()
                    || ext.as_deref().is_some_and(|e| col.ext.iter().any(|x| x.eq_ignore_ascii_case(e)));
                if ext_ok && let Some(value) = row.get(&col.id) {
                    pairs.push((format!("plugin:{}:{}", plugin.manifest.id, col.id), value.clone()));
                }
            }
            if !pairs.is_empty() {
                out.entry(path.clone()).or_default().extend(pairs);
            }
        }
    }
    out
}

/// Active usable plugins that declare both [`Capability::Vfs`] and [`Permission::Vfs`].
pub fn vfs_plugins(prefs: &Prefs) -> Vec<Installed> {
    list()
        .iter()
        .filter(|p| {
            p.usable_for(prefs)
                && prefs.active(&p.manifest.id)
                && p.manifest.capabilities.contains(&Capability::Vfs)
                && p.manifest.permissions.contains(&Permission::Vfs)
        })
        .cloned()
        .collect()
}

/// Lists a virtual directory (15 s timeout).
pub fn vfs_list(plugin_id: &str, remote_path: &str, prefs: &Prefs) -> Result<Vec<VfsEntry>, String> {
    capability_plugin(plugin_id, prefs, Capability::Vfs)?;
    let remote_path = normalize_remote_path(remote_path, true)?;
    let req_id = next_bridge_id();
    let entries = call_bridge(
        plugin_id,
        req_id,
        ToPlugin::VfsList { id: req_id, remote_path },
        Duration::from_secs(15),
        prefs,
        expect_vfs_list,
    )?;
    Ok(entries.into_iter().filter(|e| valid_remote_name(&e.name)).collect())
}

/// Downloads a virtual file into `local_dest` (60 s timeout).
pub fn vfs_download(
    plugin_id: &str,
    remote_path: &str,
    local_dest: &Path,
    prefs: &Prefs,
) -> Result<(), String> {
    capability_plugin(plugin_id, prefs, Capability::Vfs)?;
    let remote_path = normalize_remote_path(remote_path, false)?;
    let req_id = next_bridge_id();
    call_bridge(
        plugin_id,
        req_id,
        ToPlugin::VfsDownload {
            id: req_id,
            remote_path,
            local_dest: local_dest.to_path_buf(),
        },
        Duration::from_secs(60),
        prefs,
        expect_vfs_op,
    )
}

/// Uploads `local_src` as `name` into `remote_dir` (60 s timeout).
pub fn vfs_upload(
    plugin_id: &str,
    local_src: &Path,
    remote_dir: &str,
    name: &str,
    overwrite: bool,
    prefs: &Prefs,
) -> Result<(), String> {
    capability_plugin(plugin_id, prefs, Capability::Vfs)?;
    let remote_dir = normalize_remote_path(remote_dir, true)?;
    if !valid_remote_name(name) {
        return Err(tr("Недопустимый путь").into());
    }
    let req_id = next_bridge_id();
    call_bridge(
        plugin_id,
        req_id,
        ToPlugin::VfsUpload {
            id: req_id,
            local_src: local_src.to_path_buf(),
            remote_dir,
            name: name.to_string(),
            overwrite,
        },
        Duration::from_secs(60),
        prefs,
        expect_vfs_op,
    )
}

/// Creates a virtual directory (15 s timeout).
pub fn vfs_mkdir(plugin_id: &str, parent_path: &str, name: &str, prefs: &Prefs) -> Result<(), String> {
    capability_plugin(plugin_id, prefs, Capability::Vfs)?;
    let parent_path = normalize_remote_path(parent_path, true)?;
    if !valid_remote_name(name) {
        return Err(tr("Недопустимый путь").into());
    }
    let req_id = next_bridge_id();
    call_bridge(
        plugin_id,
        req_id,
        ToPlugin::VfsMkdir { id: req_id, parent_path, name: name.to_string() },
        Duration::from_secs(15),
        prefs,
        expect_vfs_op,
    )
}

/// Renames a virtual file or folder inside its parent (15 s timeout).
pub fn vfs_rename(
    plugin_id: &str,
    remote_path: &str,
    new_name: &str,
    prefs: &Prefs,
) -> Result<(), String> {
    capability_plugin(plugin_id, prefs, Capability::Vfs)?;
    let remote_path = normalize_remote_path(remote_path, false)?;
    if !valid_remote_name(new_name) {
        return Err(tr("Недопустимый путь").into());
    }
    let req_id = next_bridge_id();
    call_bridge(
        plugin_id,
        req_id,
        ToPlugin::VfsRename {
            id: req_id,
            remote_path,
            new_name: new_name.to_string(),
        },
        Duration::from_secs(15),
        prefs,
        expect_vfs_op,
    )
}

/// Deletes a virtual file or folder, never the root itself (15 s timeout).
pub fn vfs_delete(plugin_id: &str, remote_path: &str, prefs: &Prefs) -> Result<(), String> {
    capability_plugin(plugin_id, prefs, Capability::Vfs)?;
    let remote_path = normalize_remote_path(remote_path, false)?;
    let req_id = next_bridge_id();
    call_bridge(
        plugin_id,
        req_id,
        ToPlugin::VfsDelete { id: req_id, remote_path },
        Duration::from_secs(15),
        prefs,
        expect_vfs_op,
    )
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
pub(crate) mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn the_catalogue_tells_what_the_plugin_says() {
        let manifests = [
            include_str!("../plugins/downloader/plugin.json"),
            include_str!("../plugins/semantic/plugin.json"),
        ];
        let english = include_str!("../i18n/en.tsv");
        for raw in manifests {
            let m = Manifest::parse(raw).unwrap();
            let offer = CATALOG.iter().find(|o| o.id == m.id).unwrap();
            assert!(crate::plugin_updates::app_is(&m.min_app), "{}", m.min_app);
            assert_eq!(m.permissions, offer.permissions);
            assert_eq!((m.name.get("ru"), m.about.get("ru")), (offer.name, offer.about));
            for (ru, en) in [(offer.name, m.name.get("en")), (offer.about, m.about.get("en"))] {
                assert!(english.lines().any(|l| l.split_once('\t') == Some((ru, en))), "{ru}");
            }
        }
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn manifest(id: &str, api: u32) -> String {
        format!(r#"{{"api":{api},"id":"{id}","version":"1","name":{{"en":"X"}},"about":{{"en":"x"}},"program":"prog"}}"#)
    }

    /// A key made for the test, as minisign writes it.
    pub(crate) fn key(seed: u8) -> (ed25519_dalek::SigningKey, String) {
        use base64::Engine as _;
        let secret = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
        let mut public = b"Ed\x01\x02\x03\x04\x05\x06\x07\x08".to_vec();
        public.extend(secret.verifying_key().to_bytes());
        (secret, base64::engine::general_purpose::STANDARD.encode(public))
    }

    /// What `minisign -S -t <comment>` makes.
    pub(crate) fn sign(secret: &ed25519_dalek::SigningKey, data: &[u8], comment: &str) -> String {
        use base64::Engine as _;
        use blake2::Digest as _;
        use ed25519_dalek::Signer as _;
        let b64 = |d: &[u8]| base64::engine::general_purpose::STANDARD.encode(d);
        let sig = secret.sign(&blake2::Blake2b512::digest(data)).to_bytes();
        let mut line = b"ED\x01\x02\x03\x04\x05\x06\x07\x08".to_vec();
        line.extend(sig);
        let all = secret.sign(&[&sig[..], comment.as_bytes()].concat()).to_bytes();
        format!("untrusted comment: x\n{}\ntrusted comment: {comment}\n{}\n", b64(&line), b64(&all))
    }

    fn temp(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("folderfox-plugins-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn comment(id: &str) -> String {
        format!("folderfox-plugin {id} 1 {}", crate::plugin_updates::asset(id, "1"))
    }

    #[test]
    fn installs_and_replaces_a_package() {
        let root = temp("install");
        let (secret, public) = key(1);
        let program = format!("prog{}", std::env::consts::EXE_SUFFIX);
        let put = |id: &str, files: &[(&str, &[u8])], expected: Option<&str>| {
            let zip = zip_of(files);
            let sig = sign(&secret, &zip, &comment(id));
            let package = open_package(&zip, &sig, &public)?;
            install_into(&root, &package, &zip, &sig, expected)
        };
        let m = manifest("demo", API);
        let with = |body: &'static [u8]| [("plugin.json", m.as_bytes()), (program.as_str(), body)];
        assert_eq!(put("demo", &with(b"one"), Some("demo")).unwrap(), "demo");
        assert_eq!(put("demo", &with(b"two"), None).unwrap(), "demo");
        assert_eq!(std::fs::read(root.join("demo").join(&program)).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);

        // Another plugin than the one asked for, another API, no program, a path.
        let pack = |m: &str| zip_of(&[("plugin.json", m.as_bytes()), (&program, b"x")]);
        let bad = |id: &str, m: &str, expected| {
            let zip = pack(m);
            let sig = sign(&secret, &zip, &comment(id));
            open_package(&zip, &sig, &public).and_then(|p| install_into(&root, &p, &zip, &sig, expected)).is_err()
        };
        assert!(bad("other", &manifest("other", API), Some("demo")));
        assert!(bad("data", &manifest("data", API), None));
        assert!(bad("demo", &manifest("demo", API + 1), None));
        assert!(put("demo", &[("plugin.json", m.as_bytes())], None).is_err());
        assert!(put("demo", &[("plugin.json", m.as_bytes()), (&program, b"x"), ("../evil", b"x")], None).is_err());
        assert_eq!(std::fs::read(root.join("demo").join(&program)).unwrap(), b"two");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dev_local_installs_from_folder_and_unsigned_zip() {
        let root = temp("dev-local-root");
        let src = temp("dev-local-folder");
        let program = format!("prog{}", std::env::consts::EXE_SUFFIX);
        let m = manifest("devdemo", API);
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("plugin.json"), m.as_bytes()).unwrap();
        std::fs::write(src.join(&program), b"folder").unwrap();

        let installed = install_dev_local_into(&root, &src).unwrap();
        assert_eq!(installed.id, "devdemo");
        let home = root.join("devdemo");
        assert!(home.join(DEV_LOCAL).is_file() && !home.join(SIGNATURE).exists());
        assert!(is_dev_local_dir(&home));
        assert_eq!(std::fs::read(home.join(&program)).unwrap(), b"folder");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(home.join(&program)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }

        // Reinstall the same id from an unsigned zip, replacing the local copy.
        let zip = zip_of(&[("plugin.json", m.as_bytes()), (program.as_str(), b"zip")]);
        let zip_dir = temp("dev-local-zip");
        std::fs::create_dir_all(&zip_dir).unwrap();
        let zip_path = zip_dir.join("local.zip");
        std::fs::write(&zip_path, zip).unwrap();
        let installed = install_dev_local_into(&root, &zip_path).unwrap();
        assert_eq!(installed.id, "devdemo");
        assert_eq!(std::fs::read(home.join(&program)).unwrap(), b"zip");
        assert!(home.join(DEV_LOCAL).is_file() && !home.join(SIGNATURE).exists());
        assert!(!root.join(".new-devdemo").exists() && !root.join(".old-devdemo").exists());

        // A signature next to the marker makes the folder non-local.
        std::fs::write(home.join(SIGNATURE), b"sig").unwrap();
        assert!(!is_dev_local_dir(&home));

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&zip_dir);
    }

    #[test]
    fn dev_local_refuses_signed_plugins_and_zip_traversal() {
        let root = temp("dev-local-refuse");
        let program = format!("prog{}", std::env::consts::EXE_SUFFIX);
        let m = manifest("officialdemo", API);

        // An installed signed plugin must never be replaced by a local one.
        let home = root.join("officialdemo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(SIGNATURE), b"official-signature").unwrap();
        let src = temp("dev-local-src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("plugin.json"), m.as_bytes()).unwrap();
        std::fs::write(src.join(&program), b"local").unwrap();
        assert!(install_dev_local_into(&root, &src).is_err());
        assert_eq!(std::fs::read(home.join(SIGNATURE)).unwrap(), b"official-signature");
        assert!(!home.join(DEV_LOCAL).exists());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);

        // Zip entries escaping the plugin folder are rejected.
        let evil_base = temp("dev-local-evil");
        let evil_root = evil_base.join("plugins");
        std::fs::create_dir_all(&evil_root).unwrap();
        let zip = zip_of(&[("plugin.json", m.as_bytes()), (program.as_str(), b"x"), ("../evil", b"x")]);
        let zip_dir = temp("dev-local-evil-zip");
        std::fs::create_dir_all(&zip_dir).unwrap();
        let zip_path = zip_dir.join("evil.zip");
        std::fs::write(&zip_path, zip).unwrap();
        assert!(install_dev_local_into(&evil_root, &zip_path).is_err());
        assert!(!evil_root.join("officialdemo").exists());
        assert!(!evil_base.join("evil").exists());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&evil_base);
        let _ = std::fs::remove_dir_all(&zip_dir);
    }

    #[test]
    fn usable_for_requires_developer_mode_for_local_plugins() {
        let mut prefs = Prefs::default();
        assert!(!prefs.allow_unsigned_local);
        let local_manifest = Manifest::parse(&manifest("test-local", API)).unwrap();
        let local = Installed {
            manifest: local_manifest.clone(),
            dir: PathBuf::from("/nonexistent"),
            sound: false,
            dev_local: true,
        };
        assert!(!local.usable_for(&prefs));
        prefs.allow_unsigned_local = true;
        assert!(local.usable_for(&prefs));
        assert!(!local.usable(), "usable() stays signed-only");

        let signed_manifest = Manifest::parse(&manifest("test-signed", API)).unwrap();
        let signed = Installed {
            manifest: signed_manifest.clone(),
            dir: PathBuf::from("/nonexistent"),
            sound: true,
            dev_local: false,
        };
        assert!(signed.usable_for(&Prefs::default()));
        let broken = Installed {
            manifest: signed_manifest,
            dir: PathBuf::from("/nonexistent"),
            sound: false,
            dev_local: false,
        };
        assert!(!broken.usable_for(&prefs));
    }

    #[test]
    fn host_action_and_vfs_validators_are_strict() {
        assert!(is_safe_open_url("https://example.com/path?q=1#frag"));
        assert!(is_safe_open_url("https://[::1]:8443/ok"));
        for bad in [
            "",
            "http://example.com",
            "https://",
            "https:///etc/passwd",
            "https://?x=1",
            "https://#frag",
            "https://user:pass@example.com/x",
            "https://example.com/\"evil\"",
            "https://example.com/<tag>",
            "https://example.com/a\\b",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://example.com/x",
            "https://example.com/a b",
            "https://example.com/a\nb",
            "https://example.com/a\0b",
        ] {
            assert!(!is_safe_open_url(bad), "{bad}");
        }
        assert!(safe_copy_text("hello"));
        assert!(!safe_copy_text(&"a".repeat(MAX_COPY_TEXT + 1)));
        assert!(!safe_copy_text("a\0b"));
        assert!(safe_refresh_path(Path::new("/tmp")));
        assert!(!safe_refresh_path(Path::new("")));

        assert_eq!(normalize_remote_path("/photos/2026", true).as_deref(), Ok("photos/2026"));
        assert_eq!(normalize_remote_path("", true).as_deref(), Ok(""));
        assert!(normalize_remote_path("", false).is_err());
        assert!(normalize_remote_path(".", false).is_err());
        assert!(normalize_remote_path(".", true).is_err());
        assert!(normalize_remote_path("./", false).is_err());
        assert!(normalize_remote_path("/photos/./2026", true).is_err());
        assert!(normalize_remote_path("/photos//2026", true).is_err());
        assert!(normalize_remote_path("/photos/../secret", true).is_err());
        assert!(normalize_remote_path("/photos\\..\\secret", true).is_err());
        assert!(normalize_remote_path("/photos\0x", true).is_err());
        assert!(valid_remote_name("photo.jpg"));
        assert!(!valid_remote_name(""));
        assert!(!valid_remote_name("."));
        assert!(!valid_remote_name(".."));
        assert!(!valid_remote_name("../evil"));
        assert!(!valid_remote_name("a/b"));
        assert!(!valid_remote_name("a\0b"));

        // Dropping waiters for an older session serial must not affect a newer session.
        let (tx_old, rx_old) = mpsc::channel();
        let (tx_new, rx_new) = mpsc::channel();
        lock(&BRIDGE_WAITERS).insert(("serial-test".into(), 10, 1), tx_old);
        lock(&BRIDGE_WAITERS).insert(("serial-test".into(), 11, 2), tx_new);
        drop_plugin_waiters("serial-test", 10);
        assert!(matches!(rx_old.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
        assert!(matches!(rx_new.try_recv(), Err(mpsc::TryRecvError::Empty)));
        lock(&BRIDGE_WAITERS).remove(&("serial-test".into(), 11, 2));
    }

    #[test]
    fn only_our_signature_opens_a_package() {
        let ((ours, public), (theirs, _)) = (key(1), key(2));
        let program = format!("prog{}", std::env::consts::EXE_SUFFIX);
        let zip = zip_of(&[("plugin.json", manifest("demo", API).as_bytes()), (&program, b"x")]);
        let good = sign(&ours, &zip, &comment("demo"));
        assert!(open_package(&zip, &good, &public).is_ok());
        assert!(open_package(&zip, "", &public).is_err());
        assert!(open_package(&zip, &sign(&theirs, &zip, &comment("demo")), &public).is_err());
        // One more byte; signed as another plugin, version or file of the release.
        assert!(open_package(&[&zip[..], b"x"].concat(), &good, &public).is_err());
        let other = comment("demo").replacen("demo", "other", 1);
        for name in [comment("other"), other, comment("demo").replace(" 1 ", " 2 "), "folderfox 1 folderfox-v1.zip".into()] {
            assert!(open_package(&zip, &sign(&ours, &zip, &name), &public).is_err(), "{name}");
        }
        // The comment cannot be changed under a good signature.
        assert!(open_package(&zip, &good.replace(" demo 1 ", " demo 2 "), &public).is_err());
        // A plugin from the release of FolderFox 0.3.2 and older still opens.
        assert!(open_package(&zip, &sign(&ours, &zip, &format!("folderfox 1 {}", old_asset("demo", "1"))), &public).is_ok());
    }

    #[test]
    fn a_changed_plugin_is_not_run() {
        let root = temp("changed");
        let (secret, public) = key(1);
        let program = format!("prog{}", std::env::consts::EXE_SUFFIX);
        let zip = zip_of(&[("plugin.json", manifest("demo", API).as_bytes()), (&program, b"good")]);
        let sig = sign(&secret, &zip, &comment("demo"));
        let home = root.join("demo");
        let fresh = || {
            let package = open_package(&zip, &sig, &public).unwrap();
            install_into(&root, &package, &zip, &sig, None).unwrap();
            assert!(check_files(&home, &public).is_ok());
        };
        fresh();
        assert!(check_files(&home, &key(2).1).is_err());
        for (name, data) in [(program.as_str(), &b"evil"[..]), (&program, b"good and more"), ("version.dll", b"x")] {
            std::fs::write(home.join(name), data).unwrap();
            assert!(check_files(&home, &public).is_err(), "{name}");
            fresh();
        }
        for name in [PACKAGE, SIGNATURE, program.as_str()] {
            std::fs::remove_file(home.join(name)).unwrap();
            assert!(check_files(&home, &public).is_err(), "{name}");
            fresh();
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn jobs_follow_the_plugin() {
        let jobs: Jobs = Arc::default();
        let state = |phase| folderfox_plugin::Job {
            id: "1".into(),
            title: "file.zip".into(),
            phase,
            done: 5,
            total: 10,
            ..Default::default()
        };
        show_job("p", &jobs, state(Phase::Running));
        let job = lock(&jobs)["1"].job.clone();
        assert_eq!((job.done_bytes.load(Ordering::Relaxed), lock(&job.title).as_str()), (5, "file.zip"));
        show_job("p", &jobs, state(Phase::Paused));
        assert!(job.paused.load(Ordering::Relaxed) && lock(&jobs)["1"].paused);
        show_job("p", &jobs, state(Phase::Failed));
        assert!(job.finished.load(Ordering::Relaxed) && lock(&job.error).is_some());
        assert!(lock(&jobs).is_empty());
        // A late repeat of the end makes no new job.
        show_job("p", &jobs, state(Phase::Done));
        assert!(lock(&jobs).is_empty());
        lock(&crate::ops::JOBS).retain(|j| j.id != job.id);
    }

    #[test]
    fn pauses_and_cancels_reach_the_plugin() {
        let jobs: Jobs = Arc::default();
        show_job("p", &jobs, folderfox_plugin::Job { id: "1".into(), ..Default::default() });
        let job = lock(&jobs)["1"].job.clone();
        job.set_paused(true);
        job.request_cancel();
        let (tx, rx) = mpsc::channel();
        tx.send(ToPlugin::Wake).unwrap();
        drop(tx);
        let mut out = Vec::new();
        write_loop(&mut out, rx, &jobs, &AtomicBool::new(false), &AtomicU64::new(1));
        let lines: Vec<ToPlugin> =
            String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines[0], ToPlugin::Wake);
        assert!(lines.contains(&ToPlugin::Cancel { job: "1".into() }));
        assert!(lines.contains(&ToPlugin::Pause { job: "1".into(), on: true }));
        lock(&crate::ops::JOBS).retain(|j| j.id != job.id);
    }

    #[test]
    fn recover_old_plugins_restores_backup_when_home_missing() {
        let dir = std::env::temp_dir().join(format!("ff-plug-recover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let old = dir.join(".old-demo");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("marker.txt"), b"v1").unwrap();
        recover_old_plugins(&dir);
        assert!(!old.exists(), ".old backup must be moved back into place");
        assert_eq!(std::fs::read(dir.join("demo/marker.txt")).unwrap(), b"v1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inherited_appimage_is_trusted_only_from_its_mount() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let (mount, other) = (base.join("mount"), base.join("other"));
        let exe = mount.join("usr/bin/folderfox");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(&exe, b"EXE").unwrap();
        let image = base.join("folderfox.AppImage");
        std::fs::write(&image, b"IMAGE").unwrap();
        let from = |image: Option<PathBuf>, mount: Option<PathBuf>| {
            own_appimage_from(&exe, image, mount)
        };
        assert_eq!(from(Some(image.clone()), Some(mount.clone())), Some(image.clone()));
        // Inherited from another AppImage or set by hand.
        assert_eq!(from(Some(image.clone()), Some(other)), None);
        assert_eq!(from(Some(image.clone()), Some(PathBuf::from("/"))), None);
        assert_eq!(from(Some(image.clone()), None), None);
        assert_eq!(from(None, Some(mount.clone())), None);
        // Only a regular full-path file counts, never a folder or a link.
        assert_eq!(from(Some(mount.clone()), Some(mount.clone())), None);
        assert_eq!(from(Some(PathBuf::from("relative.AppImage")), Some(mount.clone())), None);
        #[cfg(unix)]
        {
            let link = base.join("link.AppImage");
            std::os::unix::fs::symlink(&image, &link).unwrap();
            assert_eq!(from(Some(link), Some(mount)), None);
        }
    }
}
