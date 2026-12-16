//! The way from a browser to FolderFox.
//!
//! The extension talks to this very program through native messaging: the
//! browser starts it, it writes the links into the inbox of the plugin and
//! wakes FolderFox, which tells the running plugin to look there.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::common::*;
use crate::queue::{Item, Kind, takes};
use crate::sites::Cookie;
use crate::{tools, torrent};

const NAME: &str = "io.github.kitsuneorg.folderfox";
/// Follows from the "key" of the extension's manifest.
const CHROME_ID: &str = "eikkphagmolmoleceglaflbmkoelimha";
const FIREFOX_ID: &str = "folderfox@kitsuneorg.github.io";
const MAX_MESSAGE: u32 = 4 << 20;
const MAX_LINKS: usize = 500;

const FILES: [(&str, &[u8]); 13] = [
    ("manifest.json", include_bytes!("../extension/manifest.json")),
    ("background.js", include_bytes!("../extension/background.js")),
    ("popup.html", include_bytes!("../extension/popup.html")),
    ("popup.js", include_bytes!("../extension/popup.js")),
    ("icon16.png", include_bytes!("../extension/icon16.png")),
    ("icon32.png", include_bytes!("../extension/icon32.png")),
    ("icon48.png", include_bytes!("../extension/icon48.png")),
    ("icon128.png", include_bytes!("../extension/icon128.png")),
    ("_locales/en/messages.json", include_bytes!("../extension/_locales/en/messages.json")),
    ("_locales/ru/messages.json", include_bytes!("../extension/_locales/ru/messages.json")),
    ("LICENSE", include_bytes!("../../../LICENSE")),
    ("media.js", include_bytes!("../extension/media.js")),
    ("button.js", include_bytes!("../extension/button.js")),
];

/// What the program needs to know when a browser starts it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Link {
    pub host: PathBuf,
    pub cookies: bool,
    /// The browsers are connected.
    pub connected: bool,
}

impl Link {
    pub fn load(data: &Path) -> Self {
        std::fs::read(data.join("browser.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, data: &Path) {
        if Self::load(data) != *self
            && let Ok(json) = serde_json::to_vec(self)
        {
            let _ = write_private(&data.join("browser.json"), &json);
        }
    }
}

/// Folder Chrome and Edge load the extension from.
pub fn extension_dir(data: &Path) -> PathBuf {
    data.join("browser-extension")
}

/// The same for Firefox: its manifest keeps the background scripts and the
/// id, which Chrome warns about.
fn firefox_dir(data: &Path) -> PathBuf {
    data.join("browser-extension-firefox")
}

/// The manifest without what only Firefox reads.
fn chrome_manifest() -> Vec<u8> {
    let mut m: serde_json::Value = serde_json::from_slice(FILES[0].1).unwrap_or_default();
    if let Some(o) = m.as_object_mut() {
        o.remove("browser_specific_settings");
    }
    if let Some(b) = m.get_mut("background").and_then(|b| b.as_object_mut()) {
        b.remove("scripts");
    }
    let mut out = serde_json::to_vec_pretty(&m).unwrap_or_default();
    out.push(b'\n');
    out
}

/// Writes the extension out, for Chrome and Edge and for Firefox; again
/// after an update. Gives the folder of the first.
pub fn unpack(data: &Path) -> std::io::Result<PathBuf> {
    let chrome = chrome_manifest();
    for (dir, firefox) in [(extension_dir(data), false), (firefox_dir(data), true)] {
        for (name, bytes) in FILES {
            let bytes = if name == "manifest.json" && !firefox { &chrome[..] } else { bytes };
            let path = dir.join(name);
            if std::fs::read(&path).is_ok_and(|b| b == bytes) {
                continue;
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, bytes)?;
        }
    }
    Ok(extension_dir(data))
}

fn manifest(program: &Path, firefox: bool) -> Vec<u8> {
    let mut m = json!({
        "name": NAME,
        "description": "FolderFox downloads",
        "path": program,
        "type": "stdio",
    });
    if firefox {
        m["allowed_extensions"] = json!([FIREFOX_ID]);
    } else {
        m["allowed_origins"] = json!([format!("chrome-extension://{CHROME_ID}/")]);
    }
    serde_json::to_vec_pretty(&m).unwrap_or_default()
}

/// Folder of a browser's settings, where it looks for manifests, Firefox or not.
#[cfg(not(windows))]
fn places() -> Vec<(PathBuf, PathBuf, bool)> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()) else { return Vec::new() };
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|c| c.is_absolute());
    let config = config.unwrap_or_else(|| home.join(".config"));
    let mut out: Vec<_> = [
        "google-chrome",
        "google-chrome-beta",
        "chromium",
        "microsoft-edge",
        "BraveSoftware/Brave-Browser",
        "vivaldi",
        "opera",
        "yandex-browser",
    ]
    .iter()
    .map(|d| (config.join(d), config.join(d).join("NativeMessagingHosts"), false))
    .collect();
    out.push((home.join(".mozilla"), home.join(".mozilla/native-messaging-hosts"), true));
    out
}

/// Registers this program with the browsers found; how many there were.
#[cfg(not(windows))]
pub fn register(_data: &Path) -> std::io::Result<usize> {
    let program = std::env::current_exe()?;
    let mut count = 0;
    for (_, dir, firefox) in places().into_iter().filter(|(home, ..)| home.is_dir()) {
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(format!("{NAME}.json")), manifest(&program, firefox))?;
        count += 1;
    }
    Ok(count)
}

/// Takes back only what points to this program.
#[cfg(not(windows))]
pub fn unregister(_data: &Path) {
    let Ok(program) = std::env::current_exe() else { return };
    for (_, dir, _) in places() {
        let file = dir.join(format!("{NAME}.json"));
        let path = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
        if path.is_some_and(|m| m["path"].as_str().map(Path::new) == Some(program.as_path())) {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Keys of the browsers: where they keep the manifests, always written or
/// only when the browser is there, Firefox or not. Brave, Vivaldi and Opera
/// look into the key of Chrome as well.
#[cfg(windows)]
const KEYS: [(&str, bool, bool); 7] = [
    (r"HKCU\Software\Google\Chrome", true, false),
    (r"HKCU\Software\Microsoft\Edge", true, false),
    (r"HKCU\Software\Mozilla", true, true),
    (r"HKCU\Software\Chromium", false, false),
    (r"HKCU\Software\BraveSoftware\Brave-Browser", false, false),
    (r"HKCU\Software\Vivaldi", false, false),
    (r"HKCU\Software\Yandex\YandexBrowser", false, false),
];

#[cfg(windows)]
fn reg(args: &[&std::ffi::OsStr]) -> Option<String> {
    let mut cmd = tools::command(&tools::system32("reg.exe"));
    let out = cmd.args(args).stdin(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(windows)]
pub fn register(data: &Path) -> std::io::Result<usize> {
    let program = std::env::current_exe()?;
    let files = [data.join("chrome-host.json"), data.join("firefox-host.json")];
    for (file, firefox) in files.iter().zip([false, true]) {
        std::fs::write(file, manifest(&program, firefox))?;
    }
    let mut count = 0;
    for (key, always, firefox) in KEYS {
        if !always && reg(&["query".as_ref(), key.as_ref()]).is_none() {
            continue;
        }
        let key = format!(r"{key}\NativeMessagingHosts\{NAME}");
        let file = files[firefox as usize].as_os_str();
        let args = ["add".as_ref(), key.as_ref(), "/ve".as_ref(), "/t".as_ref(), "REG_SZ".as_ref(), "/d".as_ref(), file, "/f".as_ref()];
        count += reg(&args).is_some() as usize;
    }
    Ok(count)
}

#[cfg(windows)]
pub fn unregister(data: &Path) {
    for (key, _, firefox) in KEYS {
        let key = format!(r"{key}\NativeMessagingHosts\{NAME}");
        let name = if firefox { "firefox-host.json" } else { "chrome-host.json" };
        // Another copy of FolderFox may have connected the browsers since.
        // Its path can hold letters `reg` prints wrongly: compares the tail.
        let tail: PathBuf = data.join(name).components().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
        let value = reg(&["query".as_ref(), key.as_ref(), "/ve".as_ref()]).unwrap_or_default();
        if value.contains(&*tail.to_string_lossy()) {
            reg(&["delete".as_ref(), key.as_ref(), "/f".as_ref()]);
        }
    }
}

/// Started by a browser? It passes the caller, Firefox after its manifest.
pub fn is_call(args: &[String]) -> bool {
    args.first().is_some_and(|a| a.starts_with("chrome-extension://"))
        || args.get(1).is_some_and(|a| a == FIREFOX_ID) && args[0].ends_with(".json")
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Message {
    #[serde(rename = "type")]
    what: String,
    links: Vec<Sent>,
}

/// A link as the extension sends it and as it lies in the inbox.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Sent {
    url: String,
    kind: String,
    referer: String,
    agent: String,
    name: String,
    /// The list of the pieces of the video on that page.
    stream: String,
    quality: String,
    cookies: Vec<Cookie>,
}

/// Answers one message of the extension.
pub fn serve(data: &Path, caller: &[String]) {
    let chrome = format!("chrome-extension://{CHROME_ID}/");
    if caller.first() != Some(&chrome) && caller.get(1).map(String::as_str) != Some(FIREFOX_ID) {
        return;
    }
    let mut stdin = std::io::stdin().lock();
    let mut len = [0; 4];
    if stdin.read_exact(&mut len).is_err() || u32::from_ne_bytes(len) > MAX_MESSAGE {
        return;
    }
    let mut text = vec![0; u32::from_ne_bytes(len) as usize];
    if stdin.read_exact(&mut text).is_err() {
        return;
    }
    // After an update of the plugin the browser gets the new extension from
    // here: the extension sees the version and reloads itself.
    if Link::load(data).connected {
        let _ = unpack(data);
    }
    let version = env!("CARGO_PKG_VERSION");
    let answer = match take(data, &text) {
        Ok(()) => json!({ "ok": true, "version": version }),
        Err(e) => json!({ "ok": false, "error": e, "version": version }),
    };
    let answer = answer.to_string();
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(&(answer.len() as u32).to_ne_bytes());
    let _ = out.write_all(answer.as_bytes()).and_then(|_| out.flush());
}

fn take(data: &Path, text: &[u8]) -> Result<(), String> {
    let msg: Message = serde_json::from_slice(text).map_err(|e| e.to_string())?;
    // Asks only for the version.
    if msg.what == "hello" {
        return Ok(());
    }
    if msg.what != "add" {
        return Err("unknown message".into());
    }
    let link = Link::load(data);
    let mut links: Vec<Sent> = msg.links.into_iter().take(MAX_LINKS).filter(|l| is_link(&l.url)).collect();
    if links.is_empty() {
        return Err("no links".into());
    }
    if !link.cookies {
        links.iter_mut().for_each(|l| l.cookies.clear());
    }
    let inbox = data.join("inbox");
    std::fs::create_dir_all(&inbox).map_err(|e| e.to_string())?;
    let json = serde_json::to_vec(&links).map_err(|e| e.to_string())?;
    write_private(&inbox.join(format!("{}.json", torrent::random())), &json).map_err(|e| e.to_string())?;
    wake(&link.host)
}

fn wake(host: &Path) -> Result<(), String> {
    if !host.is_file() {
        return Err("FolderFox was not found".into());
    }
    let start = |flags: u32| {
        let mut cmd = tools::command(host);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            cmd.creation_flags(flags);
        }
        let _ = flags;
        cmd.arg("--wake-plugin=downloader");
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
    };
    // Firefox ends everything in its job together with this program; not
    // every browser allows to leave it.
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    start(CREATE_BREAKAWAY_FROM_JOB).or_else(|_| start(0)).map(|_| ()).map_err(|e| e.to_string())
}

fn is_stream_link(url: &str) -> bool {
    let lower = url.to_lowercase();
    is_link(url) && (lower.starts_with("http://") || lower.starts_with("https://"))
}

/// Takes the links left in the inbox.
pub fn inbox(data: &Path, cookies: bool) -> Vec<Item> {
    static INBOX_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = lock(&INBOX_LOCK);
    let mut out = Vec::new();
    for entry in std::fs::read_dir(data.join("inbox")).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        // Claim atomically so a concurrent poller or Wake cannot take it too.
        let claimed = path.with_extension(format!("processing-{}", torrent::random()));
        if std::fs::rename(&path, &claimed).is_err() {
            continue;
        }
        let text = std::fs::read(&claimed);
        let _ = std::fs::remove_file(&claimed);
        let links: Vec<Sent> = text.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let clean = |s: String| if s.chars().any(char::is_control) || s.len() > 4096 { String::new() } else { s };
        out.extend(links.into_iter().filter(|l| takes(&l.url) && is_link(&l.url)).map(|l| Item {
            kind: Kind::parse(&l.kind),
            referer: clean(l.referer),
            agent: clean(l.agent),
            name: clean(l.name),
            stream: clean(l.stream).split_whitespace().next().filter(|s| is_stream_link(s)).unwrap_or("").into(),
            quality: Some(l.quality).filter(|q| q == "audio" || q.parse::<u16>().is_ok()).unwrap_or_default(),
            cookies: if cookies { l.cookies } else { Vec::new() },
            what: l.url,
            ..Default::default()
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-browser-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_id_belongs_to_the_key() {
        use base64::Engine as _;
        use sha2::Digest as _;
        let m: serde_json::Value = serde_json::from_slice(FILES[0].1).unwrap();
        let key = base64::engine::general_purpose::STANDARD.decode(m["key"].as_str().unwrap()).unwrap();
        let hex: String = sha2::Sha256::digest(&key).iter().map(|b| format!("{b:02x}")).collect();
        let id: String = hex[..32].chars().map(|c| (b'a' + c.to_digit(16).unwrap() as u8) as char).collect();
        assert_eq!(id, CHROME_ID);
        assert_eq!(m["browser_specific_settings"]["gecko"]["id"], FIREFOX_ID);
        assert_eq!(m["version"], env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn both_languages_have_every_text() {
        let keys = |ix: usize| {
            let m: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(FILES[ix].1).unwrap();
            m.keys().cloned().collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(keys(8), keys(9));
    }

    #[test]
    fn links_pass_through_the_inbox() {
        let dir = scratch("inbox");
        let text = br#"{"type":"add","links":[
            {"url":"https://a.example/x.zip","kind":"file","name":"x.zip","referer":"https://a.example/",
             "cookies":[{"domain":"a.example","hostOnly":true,"path":"/","name":"n","value":"v"}]},
            {"url":"file:///etc/passwd"},
            {"url":"https://a.example/watch","kind":"video","stream":"file:///x.m3u8","quality":"--exec"}]}"#;
        // FolderFox is not there, but the link is kept for its next start.
        assert!(take(&dir, text).is_err());
        assert!(std::fs::read_dir(dir.join("inbox")).unwrap().count() == 1);
        let items = inbox(&dir, true);
        assert_eq!((items.len(), items[0].kind, items[0].name.as_str()), (2, Kind::File, "x.zip"));
        assert!(items[1].stream.is_empty() && items[1].quality.is_empty());
        // Cookies were not allowed when the link came.
        assert!(items[0].cookies.is_empty());
        assert!(inbox(&dir, true).is_empty());

        Link { cookies: true, ..Default::default() }.save(&dir);
        let _ = take(&dir, text);
        assert_eq!(inbox(&dir, true)[0].cookies.len(), 1);
        assert!(take(&dir, br#"{"type":"run","links":[]}"#).is_err());
        assert!(take(&dir, br#"{"type":"hello"}"#).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_extension_is_written_out() {
        let dir = scratch("unpack");
        let out = unpack(&dir).unwrap();
        std::fs::write(out.join("popup.js"), b"old").unwrap();
        unpack(&dir).unwrap();
        assert_eq!(std::fs::read(out.join("popup.js")).unwrap(), FILES[3].1);
        assert!(out.join("_locales/ru/messages.json").is_file());
        // Chrome gets no Firefox keys, Firefox keeps them; the key stays.
        let read = |p: PathBuf| serde_json::from_slice::<serde_json::Value>(&std::fs::read(p).unwrap()).unwrap();
        let (chrome, firefox) = (read(out.join("manifest.json")), read(firefox_dir(&dir).join("manifest.json")));
        assert!(chrome["background"].get("scripts").is_none() && chrome.get("browser_specific_settings").is_none());
        assert!(chrome["background"]["service_worker"].is_string() && chrome["key"].is_string());
        assert!(firefox["background"]["scripts"].is_array() && firefox["browser_specific_settings"].is_object());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn knows_a_call_of_a_browser() {
        let call = |a: &[&str]| is_call(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(call(&["chrome-extension://abc/", "--parent-window=0"]));
        assert!(call(&["/x/host.json", FIREFOX_ID]));
        assert!(!call(&[]) && !call(&["--uninstall"]));
    }
}
