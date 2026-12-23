//! Updates of plugins, apart from the releases of FolderFox.
//!
//! Every plugin version is a release of its own (`plugin-<id>-v<version>`).
//! The list of them, `plugins.json`, lies in the release `plugins` and is
//! signed with the release key and the comment `folderfox-plugins <serial>`.
//! The serial only grows: an older list, even a signed one, is not taken.
//!
//! For each plugin the list names its versions with the API and the lowest
//! FolderFox they need, and the lowest version that is still safe: older
//! ones do not start and cannot be installed.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use folderfox_plugin::API;
use gpui_kit::{App, AppContext as _};
use serde::{Deserialize, Serialize};

use crate::updater::{CURRENT_VERSION, is_newer_version};

const REPO: &str = "https://github.com/kitsuneorg/folderfox/releases/download";
const INDEX: &str = ".index.json";
const INDEX_SIG: &str = ".index.minisig";
const CHECKED: &str = ".index-checked";
const MAX_INDEX: u64 = 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Index {
    pub serial: u64,
    #[serde(default)]
    pub plugins: BTreeMap<String, Entry>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Older versions have a known hole.
    #[serde(default)]
    pub lowest: String,
    #[serde(default)]
    pub versions: Vec<Release>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub api: u32,
    #[serde(default)]
    pub min_app: String,
}

impl Index {
    /// The newest version of `id` this FolderFox can run.
    pub fn pick(&self, id: &str) -> Option<&Release> {
        let entry = self.plugins.get(id)?;
        entry
            .versions
            .iter()
            .filter(|r| r.api == API && app_is(&r.min_app) && !below(&r.version, &entry.lowest))
            .reduce(|a, b| if is_newer_version(&a.version, &b.version) { b } else { a })
    }

    pub fn revoked(&self, id: &str, version: &str) -> bool {
        self.plugins.get(id).is_some_and(|e| below(version, &e.lowest))
    }
}

/// This FolderFox is `min` or newer.
pub fn app_is(min: &str) -> bool {
    min.is_empty() || !is_newer_version(CURRENT_VERSION, min)
}

fn below(version: &str, lowest: &str) -> bool {
    !lowest.is_empty() && is_newer_version(version, lowest)
}

/// `folderfox-plugin-downloader-v0.4.0-windows-x64.zip`, as CI names it.
pub fn asset(id: &str, version: &str) -> String {
    let os = if cfg!(windows) { "windows" } else { "linux" };
    asset_for_arch(id, version, os, std::env::consts::ARCH)
}

/// Release asset name for an explicit OS and target architecture.
pub fn asset_for_arch(id: &str, version: &str, os: &str, arch: &str) -> String {
    let arch = match arch {
        "aarch64" | "arm64" => "arm64",
        "x86_64" | "x64" | "amd64" => "x64",
        _ => "unsupported",
    };
    format!("folderfox-plugin-{id}-v{version}-{os}-{arch}.zip")
}

/// Plugin releases currently contain x64 binaries only. On ARM64 the index is
/// not downloaded so an incompatible x64 plugin is never installed.
pub fn arch_supported(arch: &str) -> bool {
    matches!(arch, "x86_64" | "x64" | "amd64")
}

pub fn package_url(id: &str, version: &str) -> String {
    format!("{REPO}/plugin-{id}-v{version}/{}", asset(id, version))
}

/// Reads a list and its signature; `known` is the serial seen before.
pub fn open(json: &[u8], sig: &str, key: &str, known: u64) -> Result<Index, String> {
    let comment = crate::updater::signed_text(json, sig, key)?;
    let serial = match comment.split(' ').collect::<Vec<_>>()[..] {
        ["folderfox-plugins", n] => n.parse::<u64>().map_err(|_| format!("signed for '{comment}'"))?,
        _ => return Err(format!("signed for '{comment}'")),
    };
    let index: Index = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    if index.serial != serial {
        return Err(format!("signed for '{comment}'"));
    }
    if serial < known {
        return Err(crate::i18n::trf("Список плагинов старее уже полученного ({} < {})", &[&serial.to_string(), &known.to_string()]));
    }
    Ok(index)
}

/// Read once: `Some(None)` when there is no good list on disk.
static CACHE: Mutex<Option<Option<Index>>> = Mutex::new(None);

fn dir() -> Option<PathBuf> {
    crate::plugins::local_dir().map(|d| d.join("plugins"))
}

/// The list fetched last; checked again when it is read from disk.
pub fn cached() -> Option<Index> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .get_or_insert_with(|| {
            let dir = dir()?;
            let json = crate::util::read_limited(&dir.join(INDEX), MAX_INDEX).ok()?;
            let sig = crate::util::read_limited(&dir.join(INDEX_SIG), 16 * 1024).ok()?;
            open(&json, &String::from_utf8_lossy(&sig), &crate::updater::plugin_key(), 0).ok()
        })
        .clone()
}

/// Fetches the list and keeps it.
pub fn fetch(mirror: &str) -> Result<Index, String> {
    if !arch_supported(std::env::consts::ARCH) {
        return Err(crate::i18n::tr("Плагины для этой архитектуры пока не выпускаются").into());
    }
    let url = format!("{REPO}/plugins/plugins.json");
    let (json, sig) = crate::updater::download_pair(mirror, &url, MAX_INDEX)?;
    let known = cached().map_or(0, |i| i.serial);
    let index = open(&json, &sig, &crate::updater::plugin_key(), known)?;
    if let Some(dir) = dir() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(INDEX), &json);
        let _ = std::fs::write(dir.join(INDEX_SIG), &sig);
        let _ = std::fs::write(dir.join(CHECKED), now().to_string());
    }
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Some(index.clone()));
    Ok(index)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn last_check() -> u64 {
    dir().and_then(|d| std::fs::read_to_string(d.join(CHECKED)).ok()).and_then(|t| t.trim().parse().ok()).unwrap_or(0)
}

/// A newer version of an installed plugin, from the list fetched last.
pub fn available(id: &str, installed: &str) -> Option<String> {
    if !arch_supported(std::env::consts::ARCH) {
        return None;
    }
    let index = cached()?;
    let release = index.pick(id)?;
    is_newer_version(installed, &release.version).then(|| release.version.clone())
}

/// Updates the installed plugins that have a newer version and do nothing
/// now. Returns the names of those updated.
fn update_idle(mirror: &str, lang: &str) -> Vec<String> {
    let mut done = Vec::new();
    for p in crate::plugins::list().iter().filter(|p| p.sound) {
        let id = &p.manifest.id;
        if available(id, &p.manifest.version).is_none() || crate::plugins::running(id) {
            continue;
        }
        match crate::plugins::install_offer(id, mirror) {
            Ok(()) => done.push(p.manifest.name.get(lang).to_string()),
            Err(e) => crate::report::note(format!("plugin {id} update failed: {e}")),
        }
    }
    done
}

/// Looks for new versions once a day and installs them when the plugin is
/// idle, if the settings say so.
pub fn start_background(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(60)).await;
        loop {
            let g = cx.update(|cx| crate::settings::General::get(cx));
            if g.plugins.on && g.plugins.auto_update && !crate::plugins::list().is_empty() {
                let (mirror, lang) = (g.update_mirror.clone(), g.language.clone());
                let updated = cx
                    .background_spawn(async move {
                        if now().saturating_sub(last_check()) >= 24 * 3600
                            && let Err(e) = fetch(&mirror)
                        {
                            crate::report::note(format!("plugin list: {e}"));
                        }
                        update_idle(&mirror, &lang)
                    })
                    .await;
                if !updated.is_empty() {
                    cx.update(|cx| {
                        tell(crate::i18n::trf("Плагин обновлён: {}", &[&updated.join(", ")]), cx);
                        cx.refresh_windows();
                    });
                }
            }
            // A plugin busy now is updated when it is done.
            cx.background_executor().timer(Duration::from_secs(1800)).await;
        }
    })
    .detach();
}

/// In the window in front, if any: an update is not worth more.
fn tell(text: String, cx: &mut App) {
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::notification::Notification;
    if let Some(handle) = crate::workspace::latest_window(cx) {
        let _ = handle.update(cx, |_, window, cx| {
            if window.is_window_active() {
                window.push_notification(Notification::success(text), cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tests::{key, sign};

    fn release(version: &str, api: u32, min_app: &str) -> Release {
        Release { version: version.into(), api, min_app: min_app.into() }
    }

    #[test]
    fn picks_the_newest_that_fits() {
        let mut index = Index { serial: 1, plugins: BTreeMap::new() };
        let versions = vec![
            release("0.4.0", API, "0.3.3"),
            release("0.4.10", API, ""),
            release("0.4.2", API, ""),
            release("0.9.0", API + 1, ""),
            release("0.8.0", API, "999.0.0"),
        ];
        index.plugins.insert("demo".into(), Entry { lowest: String::new(), versions });
        assert_eq!(index.pick("demo").unwrap().version, "0.4.10");
        assert!(index.pick("other").is_none());
        index.plugins.get_mut("demo").unwrap().lowest = "0.5.0".into();
        assert!(index.pick("demo").is_none());
        assert!(index.revoked("demo", "0.4.10") && !index.revoked("demo", "0.5.0") && !index.revoked("x", "0.1.0"));
    }

    #[test]
    fn only_a_signed_and_fresh_list_is_taken() {
        let ((ours, public), (theirs, _)) = (key(1), key(2));
        let json = br#"{"serial":7,"plugins":{"demo":{"versions":[{"version":"1.0.0","api":1}]}}}"#;
        let good = sign(&ours, json, "folderfox-plugins 7");
        assert_eq!(open(json, &good, &public, 7).unwrap().serial, 7);
        // Older than the one seen, another key, another serial, a release file.
        assert!(open(json, &good, &public, 8).is_err());
        assert!(open(json, &sign(&theirs, json, "folderfox-plugins 7"), &public, 0).is_err());
        assert!(open(json, &sign(&ours, json, "folderfox-plugins 8"), &public, 0).is_err());
        assert!(open(json, &sign(&ours, json, "folderfox 7 plugins.json"), &public, 0).is_err());
        assert!(open(&[&json[..], b" "].concat(), &good, &public, 0).is_err());
    }

    #[test]
    fn names_of_packages() {
        let name = asset("downloader", "0.4.0");
        assert!(name.starts_with("folderfox-plugin-downloader-v0.4.0-") && name.ends_with("-x64.zip"));
        assert!(package_url("downloader", "0.4.0").ends_with(&format!("/plugin-downloader-v0.4.0/{name}")));
    }

    #[test]
    fn package_names_and_support_match_the_architecture() {
        assert_eq!(asset_for_arch("downloader", "0.4.0", "windows", "x86_64"), "folderfox-plugin-downloader-v0.4.0-windows-x64.zip");
        assert_eq!(asset_for_arch("downloader", "0.4.0", "windows", "aarch64"), "folderfox-plugin-downloader-v0.4.0-windows-arm64.zip");
        assert_eq!(asset_for_arch("downloader", "0.4.0", "linux", "aarch64"), "folderfox-plugin-downloader-v0.4.0-linux-arm64.zip");
        assert!(arch_supported("x86_64"));
        assert!(!arch_supported("aarch64"));
    }
}
