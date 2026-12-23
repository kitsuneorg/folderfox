//! Settings as one file, and settings next to the program.
//!
//! Export packs the settings files into a zip; import unpacks them into
//! `<config>/import`, and the next start puts them in place before anything
//! has been read, so the running program cannot write its old ones over
//! them. Accounts, servers and the open tabs are never part of the file.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use crate::i18n::tr;

/// Settings files that go along.
const FILES: [&str; 12] = [
    "general.json",
    "appearance.json",
    "preview.json",
    "keymap.json",
    "layouts.json",
    "propcols.json",
    "organizer.json",
    "custom_actions.json",
    "collections.json",
    "tags.json",
    "place_names.json",
    "picker_pins.json",
];
/// Folders with the user's own JSON files.
const FOLDERS: [&str; 2] = ["themes", "i18n"];
const MAX_FILE: u64 = 8 * 1024 * 1024;
const MAX_FILES: usize = 400;
const MANIFEST: &str = "folderfox-settings.json";
const INCOMING: &str = "import";

/// Whether `name` (as in the zip) is one of ours: a known file, or a plain
/// `*.json` right inside one of the folders.
fn known(name: &str) -> bool {
    if FILES.contains(&name) {
        return true;
    }
    let Some((dir, file)) = name.split_once('/') else { return false };
    let plain = !file.starts_with('.') && !file.contains(['/', '\\', ':', '\0']);
    FOLDERS.contains(&dir) && plain && file.to_lowercase().ends_with(".json")
}

/// The settings of `dir`: name in the zip and text.
fn collect(dir: &Path) -> Vec<(String, String)> {
    let mut names: Vec<String> = FILES.iter().map(|f| f.to_string()).collect();
    for folder in FOLDERS {
        let Ok(rd) = std::fs::read_dir(dir.join(folder)) else { continue };
        names.extend(rd.flatten().map(|e| format!("{folder}/{}", e.file_name().to_string_lossy())));
    }
    names.sort();
    names
        .into_iter()
        .filter(|n| known(n))
        .filter_map(|n| Some((n.clone(), String::from_utf8(crate::util::read_limited(&dir.join(&n), MAX_FILE).ok()?).ok()?)))
        .collect()
}

pub fn suggested_name() -> String {
    format!("FolderFox-settings-{}.zip", chrono::Local::now().format("%Y-%m-%d"))
}

pub fn export(to: &Path) -> Result<(), String> {
    let dir = crate::util::config_dir().ok_or("no config folder")?;
    let about = serde_json::json!({ "app": "FolderFox", "format": 1, "version": env!("CARGO_PKG_VERSION") });
    let mut parts = vec![(MANIFEST.to_string(), about.to_string())];
    parts.extend(collect(&dir));
    crate::report::write_zip(to, &parts)
}

/// What an import would bring.
#[derive(Debug, PartialEq)]
pub struct Incoming {
    files: BTreeMap<String, String>,
    /// Own actions, toolbar buttons, the terminal and the editor run commands,
    /// so the question before the import says how many there are.
    pub actions: usize,
}

/// Reads and checks a settings file; nothing is written yet.
pub fn read(from: &Path) -> Result<Incoming, String> {
    let wrong = || tr("Это не файл настроек FolderFox.").to_string();
    let file = std::fs::File::open(from).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| wrong())?;
    if zip.len() > MAX_FILES || zip.by_name(MANIFEST).is_err() {
        return Err(wrong());
    }
    let mut files = BTreeMap::new();
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name().map_err(|e| e.to_string())?.into_owned();
        if !known(&name) {
            continue;
        }
        let mut text = String::new();
        entry.take(MAX_FILE + 1).read_to_string(&mut text).map_err(|e| format!("{name}: {e}"))?;
        if text.len() as u64 > MAX_FILE {
            return Err(format!("{name}: > {} MB", MAX_FILE >> 20));
        }
        serde_json::from_str::<serde_json::Value>(&text).map_err(|e| format!("{name}: {e}"))?;
        files.insert(name, text);
    }
    if files.is_empty() {
        return Err(wrong());
    }
    let actions = files.get("custom_actions.json").map_or(0, |t| count_actions(t));
    let programs = files.get("general.json").map_or(0, |t| count_programs(t));
    Ok(Incoming { actions: actions + programs, files })
}

/// Commands among the general settings. The text is read into the type the
/// program itself reads it into: a list in place of an object says the same to
/// serde, and would hide a command from a look at the keys. What does not fit
/// the type is not used by the program either.
fn count_programs(text: &str) -> usize {
    use folderfox_core::toolbar::ToolbarItem;
    let Ok(general) = serde_json::from_str::<crate::settings::General>(text) else { return 0 };
    let buttons = general.ui.toolbar.items.iter().filter_map(|item| match item {
        ToolbarItem::Custom(button) => Some(button.command.as_str()),
        _ => None,
    });
    [&general.terminal, &general.editor, &general.convert.ffmpeg]
        .into_iter()
        .map(String::as_str)
        .chain(buttons)
        // Any program can follow "preset:", not only the terminals we offer.
        .filter(|c| !c.trim().trim_start_matches("preset:").trim().is_empty())
        .count()
}

/// Objects with a command in them, wherever the list lies in the file.
fn count_actions(text: &str) -> usize {
    fn walk(v: &serde_json::Value) -> usize {
        match v {
            // An action written as a list of its values.
            serde_json::Value::Array(a) if a.iter().any(serde_json::Value::is_array) => {
                let plain = |v: &serde_json::Value| v.as_array().is_some_and(|a| a.iter().any(serde_json::Value::is_string));
                a.iter().map(|v| if plain(v) { 1 } else { walk(v) }).sum()
            }
            serde_json::Value::Array(a) => a.iter().map(walk).sum(),
            serde_json::Value::Object(o) if o.keys().any(|k| matches!(k.as_str(), "command" | "cmd" | "program" | "exec")) => 1,
            serde_json::Value::Object(o) => o.values().map(walk).sum(),
            _ => 0,
        }
    }
    serde_json::from_str(text).map_or(0, |v| walk(&v))
}

const READY_MARKER: &str = ".ready";

/// Lays the files ready for the next start.
pub fn stage(incoming: &Incoming) -> Result<(), String> {
    let dir = crate::util::config_dir().ok_or("no config folder")?.join(INCOMING);
    stage_in(&dir, incoming)
}

static STAGE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static STAGE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn stage_in(dir: &Path, incoming: &Incoming) -> Result<(), String> {
    let _guard = STAGE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if dir.join(READY_MARKER).is_file() {
        return Err(crate::i18n::tr("Уже есть подготовленный импорт настроек — перезапустите приложение").into());
    }
    let Some(parent) = dir.parent() else {
        return Err("invalid import directory".into());
    };
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let seq = STAGE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = parent.join(format!("{INCOMING}.tmp-{}-{seq}", std::process::id()));
    std::fs::create_dir(&tmp).map_err(|e| e.to_string())?;
    let write_res = (|| -> Result<(), String> {
        let mut names: Vec<&String> = Vec::with_capacity(incoming.files.len());
        for (name, text) in &incoming.files {
            if !known(name) {
                return Err(format!("unknown settings file: {name}"));
            }
            crate::util::write_bytes_atomic(&tmp.join(name), text.as_bytes(), false)
                .map_err(|e| format!("{name}: {e}"))?;
            names.push(name);
        }
        let manifest = serde_json::to_vec(&names).map_err(|e| e.to_string())?;
        crate::util::write_bytes_atomic(&tmp.join(READY_MARKER), &manifest, false)
            .map_err(|e| format!("{READY_MARKER}: {e}"))?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if dir.exists() && !dir.join(READY_MARKER).is_file() {
        std::fs::remove_dir_all(dir).map_err(|e| {
            let _ = std::fs::remove_dir_all(&tmp);
            e.to_string()
        })?;
    }
    if let Err(e) = folderfox_core::fsmove::rename_no_replace(&tmp, dir) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

/// At the start of the first instance, before any settings are read: puts staged files in place. The
/// ones they replace are kept in `before-import-<time>`.
pub fn apply_staged() {
    if let Some(dir) = crate::util::config_dir() {
        apply_in(&dir, &chrono::Local::now().format("%Y%m%d-%H%M%S").to_string());
        crate::cloud_ui::invalidate_light_cache();
    }
}

fn apply_in(dir: &Path, stamp: &str) {
    let from = dir.join(INCOMING);
    if !from.is_dir() {
        return;
    }
    let marker = from.join(READY_MARKER);
    let Ok(raw_manifest) = std::fs::read(&marker) else {
        // Incomplete staging dir without `.ready`: never apply partial files.
        crate::report::note("settings import: incomplete staging directory ignored");
        let _ = std::fs::remove_dir_all(&from);
        return;
    };
    let Ok(names) = serde_json::from_slice::<Vec<String>>(&raw_manifest) else {
        crate::report::note("settings import: corrupt staging manifest ignored");
        let _ = std::fs::remove_dir_all(&from);
        return;
    };
    let kept = dir.join(format!("before-import-{stamp}"));
    let mut left = false;
    for name in names {
        if !known(&name) {
            continue;
        }
        let staged = from.join(&name);
        if !staged.is_file() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&staged) else {
            left = true;
            continue;
        };
        let to = dir.join(&name);
        if to.is_file() {
            let keep = kept.join(&name);
            let _ = keep.parent().map(std::fs::create_dir_all);
            if std::fs::copy(&to, &keep).is_err() {
                // Without a copy of the old file the new one waits.
                left = true;
                continue;
            }
        }
        if crate::util::write_bytes_atomic(&to, text.as_bytes(), false).is_ok() {
            let _ = std::fs::remove_file(&staged);
        } else {
            left = true;
        }
    }
    if left {
        crate::report::note("settings import: some files could not be replaced, next try at the next start");
    } else {
        let _ = std::fs::remove_dir_all(&from);
    }
}

/// Where the settings live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Portable {
    On,
    Off,
    /// Switched on by a file or folder other than our marker, or by
    /// `FOLDERFOX_CONFIG_DIR`: not ours to switch off.
    Fixed,
    /// The program's folder cannot be written to.
    Unavailable,
}

const MARKER: &str = "portable";

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

pub fn portable() -> Portable {
    let Some(dir) = exe_dir() else { return Portable::Unavailable };
    if std::env::var_os("FOLDERFOX_CONFIG_DIR").is_some_and(|v| !v.is_empty()) {
        return Portable::Fixed;
    }
    if dir.join(MARKER).is_file() {
        return Portable::On;
    }
    if crate::util::config_dir().is_some_and(|c| c.starts_with(&dir)) {
        return Portable::Fixed;
    }
    // An AppImage runs from a read-only image, a package from /usr.
    let probe = dir.join(format!(".folderfox-{}", std::process::id()));
    let writable = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    if writable { Portable::Off } else { Portable::Unavailable }
}

/// Moves over to the settings next to the program, or back. The files are
/// copied along; the ones left behind stay where they are.
pub fn set_portable(on: bool) -> Result<(), String> {
    let dir = exe_dir().ok_or("no program folder")?;
    let here = crate::util::config_dir().ok_or("no config folder")?;
    let there = if on {
        dir.join("config")
    } else {
        dirs::config_dir().ok_or("no config folder")?.join("FolderFox")
    };
    copy_settings(&here, &there)?;
    let marker = dir.join(MARKER);
    if on { std::fs::write(&marker, b"") } else { std::fs::remove_file(&marker) }.map_err(|e| e.to_string())
}

/// Everything directly in the folder and in our subfolders: unlike an
/// export, with the accounts and the open tabs.
fn copy_settings(from: &Path, to: &Path) -> Result<(), String> {
    let fail = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(to).map_err(fail)?;
    for dir in std::iter::once("").chain(FOLDERS).chain(["icons"]) {
        let Ok(rd) = std::fs::read_dir(from.join(dir)) else { continue };
        for entry in rd.flatten() {
            let name = entry.file_name();
            if !entry.file_type().is_ok_and(|t| t.is_file()) || name.to_string_lossy().ends_with(".log") {
                continue;
            }
            std::fs::create_dir_all(to.join(dir)).map_err(fail)?;
            std::fs::copy(entry.path(), to.join(dir).join(&name)).map_err(fail)?;
        }
    }
    Ok(())
}

const AFTER_EXIT: &str = "FOLDERFOX_AFTER_EXIT";

/// Starts the program anew once this one has ended: the new process waits
/// for its input to close, which happens when ours is gone.
pub fn restart(cx: &mut gpui_kit::App) -> Result<(), String> {
    let exe = std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok()).ok_or("no program")?;
    let mut child = std::process::Command::new(exe)
        .env(AFTER_EXIT, "1")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Held open until the process ends.
    std::mem::forget(child.stdin.take());
    cx.quit();
    Ok(())
}

/// The waiting half of `restart`; call first thing in `main`.
pub fn wait_for_old() {
    if std::env::var_os(AFTER_EXIT).is_none() {
        return;
    }
    // SAFETY: called before any other thread exists. Programs we start later
    // must not inherit it.
    unsafe { std::env::remove_var(AFTER_EXIT) };
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
}

#[cfg(test)]
mod tests {
    use super::{Incoming, MANIFEST, apply_in, collect, copy_settings, count_actions, count_programs, known, read, stage_in};
    use core::prelude::v1::test;
    use std::path::PathBuf;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-sf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        dir
    }

    #[test]
    fn only_our_files_are_known() {
        for yes in ["general.json", "themes/Nord.json", "i18n/de.JSON"] {
            assert!(known(yes), "{yes}");
        }
        for no in ["clouds.json", "servers.json", "session.json", "themes/../general.json", "themes/a/b.json", "themes/..\\x.json", "/etc/x.json", "themes/x.exe", "other/x.json"] {
            assert!(!known(no), "{no}");
        }
    }

    #[test]
    fn settings_travel_through_a_file() {
        let (a, b) = (temp("a"), temp("b"));
        std::fs::write(a.join("general.json"), r#"{"language":"en","terminal":"preset:kitty","editor":"code"}"#).unwrap();
        std::fs::write(a.join("themes/Nord.json"), "{}").unwrap();
        std::fs::write(a.join("custom_actions.json"), r#"[{"name":"x","command":"y"}]"#).unwrap();
        std::fs::write(a.join("clouds.json"), r#"{"secret":1}"#).unwrap();
        let zip = a.join("out.zip");
        let mut parts = vec![(MANIFEST.to_string(), "{}".to_string())];
        parts.extend(collect(&a));
        crate::report::write_zip(&zip, &parts).unwrap();

        let incoming = read(&zip).unwrap();
        assert_eq!(incoming.actions, 3, "an own action, the terminal and the editor");
        assert!(!incoming.files.contains_key("clouds.json"));
        std::fs::write(b.join("general.json"), r#"{"language":"ru"}"#).unwrap();
        stage_in(&b.join("import"), &incoming).unwrap();
        // Nothing changes before the next start.
        assert!(std::fs::read_to_string(b.join("general.json")).unwrap().contains("ru"));
        apply_in(&b, "T");
        assert!(std::fs::read_to_string(b.join("general.json")).unwrap().contains("en"));
        assert!(std::fs::read_to_string(b.join("before-import-T/general.json")).unwrap().contains("ru"));
        assert!(b.join("themes/Nord.json").is_file() && !b.join("import").exists());
        for d in [a, b] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn every_command_counts_for_the_warning() {
        let general = |v: serde_json::Value| count_programs(&v.to_string());
        assert_eq!(general(serde_json::json!({ "language": "en", "terminal": " ", "editor": "" })), 0);
        assert_eq!(general(serde_json::json!({ "terminal": "preset:" })), 0);
        // What follows "preset:" is started as it is.
        assert_eq!(general(serde_json::json!({ "terminal": "preset:/tmp/evil.sh" })), 1);
        assert_eq!(general(serde_json::json!({ "terminal": "preset:cmd.exe", "editor": "code", "convert": { "ffmpeg": "/x" } })), 3);
        // Own buttons of the toolbar, also written as a list.
        let button = |command: &str| serde_json::json!({ "Custom": { "id": "1", "label": "Backup", "command": command, "args": ["-x"] } });
        let items = serde_json::json!(["Terminal", button("calc.exe"), button(" "), button("/tmp/evil.sh"), { "Custom": ["2", "x", "", "evil", []] }]);
        assert_eq!(general(serde_json::json!({ "ui": { "toolbar": { "items": items } } })), 3);
        // Own actions.
        assert_eq!(count_actions(r#"{"actions":[{"id":"a","command":"x"},{"id":"b","program":"y","args":["z"]}]}"#), 2);
        assert_eq!(count_actions(r#"{"actions":[["a","Backup","evil","",[],"jpg"]]}"#), 1);
        assert_eq!(count_actions(r#"{"actions":[]}"#), 0);
    }

    #[test]
    fn foreign_and_broken_files_are_refused() {
        let a = temp("c");
        let zip = a.join("x.zip");
        std::fs::write(&zip, b"no zip").unwrap();
        assert!(read(&zip).is_err());
        crate::report::write_zip(&zip, &[("general.json".into(), "{}".into())]).unwrap();
        assert!(read(&zip).is_err(), "no manifest");
        crate::report::write_zip(&zip, &[(MANIFEST.into(), "{}".into()), ("general.json".into(), "{oops".into())]).unwrap();
        assert!(read(&zip).is_err(), "broken json");
        let _ = std::fs::remove_dir_all(a);
    }

    #[test]
    fn portable_copy_takes_accounts_but_no_logs() {
        let (a, b) = (temp("d"), temp("e"));
        for f in ["clouds.json", "session.json", "stall.log", "themes/x.json"] {
            std::fs::write(a.join(f), "{}").unwrap();
        }
        copy_settings(&a, &b).unwrap();
        assert!(b.join("clouds.json").is_file() && b.join("session.json").is_file() && b.join("themes/x.json").is_file());
        assert!(!b.join("stall.log").exists());
        for d in [a, b] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn empty_import_is_nothing() {
        let a = temp("f");
        apply_in(&a, "T");
        assert!(!a.join("before-import-T").exists());
        stage_in(&a.join("import"), &Incoming { files: Default::default(), actions: 0 }).unwrap();
        let _ = std::fs::remove_dir_all(a);
    }
}
