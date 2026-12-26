//! Downloader plugin of FolderFox: files over HTTP in several connections,
//! torrents and FTP through aria2, video and picture sites through yt-dlp
//! and gallery-dl, links from a browser through its extension.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod browser;
mod common;
mod config;
mod http;
mod queue;
mod sites;
mod tools;
mod torrent;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use folderfox_plugin::{FromPlugin, ToPlugin, Values, receive, send};

use common::{set_language, t};
use config::Config;
use queue::{Item, Kind, Queue};

/// Data folder of the plugin, seen from its program.
fn own_data() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.parent()?.join("data").join("downloader"))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--uninstall") {
        browser::unregister(&own_data().unwrap_or_default());
        return;
    }
    if browser::is_call(&args) {
        if let Some(data) = own_data() {
            browser::serve(&data, &args);
        }
        return;
    }
    let mut plugin: Option<Plugin> = None;
    // Why there is none.
    let mut trouble = String::new();
    let mut seen = 0;
    receive(|msg| {
        match (&mut plugin, msg) {
            (None, ToPlugin::Hello { lang, data, host, downloads, settings, ffmpeg, .. }) => {
                set_language(&lang);
                match Plugin::start(data, host, downloads, &settings, ffmpeg) {
                    Ok(p) => plugin = Some(p),
                    Err(e) => trouble = e,
                }
            }
            (Some(p), msg) => p.take(msg),
            (None, ToPlugin::Run { .. }) => {
                send(&FromPlugin::Say { text: trouble.clone() });
            }
            (None, _) => {}
        }
        seen += 1;
        match &plugin {
            Some(p) => {
                p.queue.seen.store(seen, Ordering::SeqCst);
                p.queue.idle();
            }
            None => {
                send(&FromPlugin::Idle { seen });
            }
        }
    });
    if let Some(p) = plugin {
        p.queue.leave();
    }
}

struct Plugin {
    queue: Arc<Queue>,
    data: PathBuf,
    host: PathBuf,
    downloads: PathBuf,
    /// Held while this copy owns the list.
    _lock: std::fs::File,
}

/// Takes the list for this copy; held as long as the file is open. The file
/// is opened for reading too: Windows locks nothing that is append-only.
fn own_list(data: &Path) -> Result<std::fs::File, String> {
    let file = data.join("lock");
    let fail = |e: std::io::Error| format!("{}: {e}", file.display());
    let lock = std::fs::File::options().create(true).read(true).append(true).open(&file).map_err(fail)?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(t("the list is in use by another FolderFox", "список занят другим запущенным FolderFox").into())
        }
        Err(std::fs::TryLockError::Error(e)) => Err(fail(e)),
    }
}

impl Plugin {
    /// An error when another copy has the list.
    fn start(
        data: PathBuf,
        host: PathBuf,
        downloads: PathBuf,
        settings: &Values,
        ffmpeg: Option<PathBuf>,
    ) -> Result<Plugin, String> {
        let lock = own_list(&data)?;
        // Cookie files of a copy that was killed.
        for f in std::fs::read_dir(&data).into_iter().flatten().flatten() {
            if f.file_name().to_string_lossy().starts_with("cookies-") {
                let _ = std::fs::remove_file(f.path());
            }
        }
        let config = Config::new(settings, &downloads);
        let queue = Queue::new(data.clone(), ffmpeg, config, |m| {
            send(&m);
        });
        let plugin = Plugin { queue, data, host, downloads, _lock: lock };
        plugin.remember();
        if browser::Link::load(&plugin.data).connected {
            let _ = browser::unpack(&plugin.data);
            let _ = browser::register(&plugin.data);
        }
        plugin.queue.load();
        plugin.inbox();
        // A link may come through another copy of FolderFox, which cannot
        // reach this one.
        let (queue, data) = (plugin.queue.clone(), plugin.data.clone());
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(2));
                take_inbox(&queue, &data);
            }
        });
        Ok(plugin)
    }

    fn remember(&self) {
        let cookies = common::lock(&self.queue.config).cookies;
        let connected = browser::Link::load(&self.data).connected;
        browser::Link { host: self.host.clone(), cookies, connected }.save(&self.data);
    }

    fn inbox(&self) {
        take_inbox(&self.queue, &self.data);
    }

    fn take(&self, msg: ToPlugin) {
        match msg {
            ToPlugin::Hello { .. } => {}
            ToPlugin::Settings { settings } => {
                self.queue.configure(Config::new(&settings, &self.downloads));
                self.remember();
            }
            ToPlugin::Run { action, dir, paths, values } => self.run(&action, dir, paths, &values),
            ToPlugin::Pause { job, on } => self.queue.pause(&job, on),
            ToPlugin::Cancel { job } => self.queue.cancel(&job),
            ToPlugin::Again { item, link } => self.queue.again(&item, &link),
            ToPlugin::Forget { item } => self.queue.forget(&item),
            ToPlugin::Wake => self.inbox(),
            ToPlugin::Search { .. } => {}
            _ => {}
        }
    }

    fn run(&self, action: &str, dir: Option<PathBuf>, paths: Vec<PathBuf>, values: &Values) {
        match action {
            "links" => {
                let mut items = items_of(values);
                let sum = values.get("sum").map_or("", |s| s.trim()).to_lowercase();
                if !sum.is_empty() {
                    let right = sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit());
                    match items.as_mut_slice() {
                        [one] if right => one.sum = sum,
                        _ => {
                            self.queue.say(t(
                                "SHA-256 has 64 digits and belongs to one link; nothing was started",
                                "SHA-256 состоит из 64 знаков и относится к одной ссылке; ничего не запущено",
                            ));
                            return;
                        }
                    }
                }
                if items.is_empty() {
                    self.queue.say(t("there are no links in the text", "в тексте нет ссылок"));
                }
                self.queue.add(items);
            }
            "torrent" => {
                let dir = dir.filter(|d| d.is_absolute());
                let item = |p: PathBuf| Item { what: p.to_string_lossy().into(), dir: dir.clone(), ..Default::default() };
                self.queue.add(paths.into_iter().map(item).filter(|i| queue::takes(&i.what)).collect());
            }
            "update" => self.queue.add(vec![Item { kind: Kind::Tools, ..Default::default() }]),
            "browser" => self.connect(),
            _ => {}
        }
    }

    fn connect(&self) {
        let done = browser::unpack(&self.data).and_then(|dir| Ok((dir, browser::register(&self.data)?)));
        match done {
            Ok((_, 0)) => self.queue.say(t("no browser was found", "браузер не найден")),
            Ok((dir, _)) => {
                let link = browser::Link { connected: true, ..browser::Link::load(&self.data) };
                link.save(&self.data);
                send(&FromPlugin::Open { path: dir });
                self.queue.say(t(
                    "open the extensions page of the browser (chrome://extensions), switch on the developer mode, press “Load unpacked” and choose the folder just opened",
                    "откройте в браузере страницу расширений (chrome://extensions), включите режим разработчика, нажмите «Загрузить распакованное расширение» и выберите открывшуюся папку",
                ));
            }
            Err(e) => self.queue.say(e.to_string()),
        }
    }
}

fn take_inbox(queue: &Arc<Queue>, data: &Path) {
    let cookies = common::lock(&queue.config).cookies;
    let items = browser::inbox(data, cookies);
    if !items.is_empty() {
        queue.add(items);
    }
}

/// What the questions of "Download by link" were answered with.
fn items_of(values: &Values) -> Vec<Item> {
    let text = |id: &str| values.get(id).map_or("", |s| s.trim());
    let dir = Some(text("dir")).filter(|d| Path::new(d).is_absolute()).map(PathBuf::from);
    text("links")
        .split_whitespace()
        .filter(|l| common::is_link(l))
        .map(|l| Item {
            what: l.into(),
            kind: Kind::parse(text("kind")),
            dir: dir.clone(),
            playlist: text("playlist") == "1",
            ..Default::default()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_fits_the_program() {
        let m = folderfox_plugin::Manifest::parse(include_str!("../plugin.json")).unwrap();
        assert_eq!((m.version.as_str(), m.program.as_str()), (env!("CARGO_PKG_VERSION"), env!("CARGO_PKG_NAME")));
        let ids: Vec<&str> = m.actions.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["links", "torrent", "update", "browser"]);
        // Every text is there in both languages.
        let json: serde_json::Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        fn check(v: &serde_json::Value) {
            match v {
                serde_json::Value::Object(o) => {
                    assert_eq!(o.contains_key("en"), o.contains_key("ru"), "{v}");
                    o.values().for_each(check);
                }
                serde_json::Value::Array(a) => a.iter().for_each(check),
                _ => {}
            }
        }
        check(&json);
    }

    #[test]
    fn one_copy_has_the_list() {
        let dir = std::env::temp_dir().join(format!("folderfox-dl-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = own_list(&dir).unwrap();
        assert!(own_list(&dir).is_err());
        drop(first);
        drop(own_list(&dir).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn answers_become_downloads() {
        let values: Values = [("links", "https://a.example/1 nonsense\nmagnet:?xt=urn:btih:0"), ("kind", "audio"), ("dir", "x")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into();
        let items = items_of(&values);
        assert_eq!((items.len(), items[0].kind, &items[0].dir), (2, Kind::Audio, &None));
    }
}
