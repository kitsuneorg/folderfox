//! The list of downloads: what waits, what runs, what survives a restart.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use folderfox_plugin::{FromPlugin, Job, Phase, RESUME_FILE};
use serde::{Deserialize, Serialize};

use crate::common::*;
use crate::config::{Config, group};
use crate::sites::{self, Cookie, Site};
use crate::tools::{self, Tool};
use crate::{http, torrent};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The link as it is, even a web page.
    File,
    Video,
    Audio,
    Pictures,
    /// All pictures of the account a link belongs to.
    Account,
    /// Its videos too.
    Everything,
    /// Refreshes the programs; not a download.
    Tools,
    /// Decided by the link.
    #[default]
    #[serde(other)]
    Auto,
}

impl Kind {
    pub fn parse(text: &str) -> Self {
        match text {
            "file" => Kind::File,
            "video" => Kind::Video,
            "audio" => Kind::Audio,
            "pictures" => Kind::Pictures,
            "account" => Kind::Account,
            "everything" => Kind::Everything,
            _ => Kind::Auto,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    pub id: String,
    /// A link or the path of a torrent file.
    pub what: String,
    pub kind: Kind,
    /// Set when the user chose a folder, else the options decide.
    pub dir: Option<PathBuf>,
    pub playlist: bool,
    pub referer: String,
    pub agent: String,
    pub name: String,
    pub title: String,
    /// The list of a video's pieces (m3u8, mpd) the browser saw on the page.
    pub stream: String,
    /// Height or "audio", instead of the option.
    pub quality: String,
    /// SHA-256 the file must have.
    pub sum: String,
    /// The file is here, only its sum is not checked yet.
    pub have: Option<PathBuf>,
    pub paused: bool,
    pub done: u64,
    pub total: u64,
    /// Never written to the disk with the list.
    #[serde(skip)]
    pub cookies: Vec<Cookie>,
}

struct Entry {
    item: Item,
    /// Set while it runs.
    ctl: Option<Arc<Ctl>>,
    sharing: bool,
    /// Where it is saved, once that is known.
    dest: Option<PathBuf>,
    file: Option<PathBuf>,
    /// `file` is a verified local video that may be played while downloading.
    streamable: bool,
    /// Its sum was the right one.
    checked: bool,
    /// The last progress.
    last: Progress,
}

impl Entry {
    fn new(item: Item) -> Self {
        Self {
            item,
            ctl: None,
            sharing: false,
            dest: None,
            file: None,
            streamable: false,
            checked: false,
            last: Progress::default(),
        }
    }
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    leaving: bool,
}

pub struct Queue {
    data: PathBuf,
    ffmpeg: Option<PathBuf>,
    pub config: Mutex<Config>,
    limit: Arc<Limit>,
    hosts: http::Hosts,
    state: Mutex<State>,
    /// Messages of FolderFox taken so far.
    pub seen: AtomicU64,
    out: Box<dyn Fn(FromPlugin) + Send + Sync>,
}

impl Queue {
    pub fn new(
        data: PathBuf,
        ffmpeg: Option<PathBuf>,
        config: Config,
        out: impl Fn(FromPlugin) + Send + Sync + 'static,
    ) -> Arc<Self> {
        let limit = Arc::new(Limit::default());
        limit.rate.store(config.rate, Ordering::Relaxed);
        let (config, state, seen) = (Mutex::new(config), Mutex::default(), AtomicU64::new(0));
        let hosts = http::Hosts::load(data.join("hosts.json"));
        Arc::new(Self { data, ffmpeg, config, limit, hosts, state, seen, out: Box::new(out) })
    }

    pub fn say(&self, text: impl Into<String>) {
        (self.out)(FromPlugin::Say { text: text.into() });
    }

    pub fn configure(self: &Arc<Self>, config: Config) {
        self.limit.rate.store(config.rate, Ordering::Relaxed);
        *lock(&self.config) = config;
        self.schedule();
    }

    fn file(&self) -> PathBuf {
        self.data.join("queue.json")
    }

    /// Brings back the list of the last time.
    pub fn load(self: &Arc<Self>) {
        let items: Vec<Item> =
            std::fs::read(self.file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let items = items.into_iter().filter(|i| takes(&i.what)).collect();
        self.add(items);
    }

    /// Adds what is not in the list yet.
    pub fn add(self: &Arc<Self>, items: Vec<Item>) {
        {
            let mut state = lock(&self.state);
            let mut known: HashSet<(String, Option<PathBuf>, u8)> = HashSet::new();
            // A file is a file, asked for or found out.
            let kind = |k: Kind| if k == Kind::File { Kind::Auto } else { k } as u8;
            let key = |i: &Item| (i.what.clone(), i.dir.clone(), kind(i.kind));
            known.extend(state.entries.iter().map(|e| key(&e.item)));
            for mut item in items {
                if !known.insert(key(&item)) {
                    continue;
                }
                if item.id.is_empty() {
                    item.id = torrent::random();
                }
                if item.title.is_empty() {
                    item.title = first_title(&item);
                }
                let phase = if item.paused { Phase::Paused } else { Phase::Queued };
                let entry = Entry::new(item);
                self.tell(&entry, phase, "", "");
                state.entries.push(entry);
            }
            self.save(&state);
        }
        self.schedule();
    }

    fn save(&self, state: &State) {
        let items: Vec<&Item> = state.entries.iter().map(|e| &e.item).filter(|i| i.kind != Kind::Tools).collect();
        let mark = self.data.join(RESUME_FILE);
        if items.is_empty() {
            let _ = std::fs::remove_file(self.file());
            let _ = std::fs::remove_file(mark);
            return;
        }
        if let Ok(json) = serde_json::to_vec(&items) {
            let _ = write_private(&self.file(), &json);
            let _ = std::fs::write(mark, b"");
        }
    }

    fn tell(&self, entry: &Entry, phase: Phase, note: &str, error: &str) {
        let item = &entry.item;
        let dest = entry.dest.clone().or(item.dir.clone()).unwrap_or_else(|| lock(&self.config).base.clone());
        let again = if phase.is_over() && item.kind != Kind::Tools {
            // The same folder, so that what is there already is found.
            let item = Item { dir: Some(dest.clone()), paused: false, ..item.clone() };
            serde_json::to_string(&item).unwrap_or_default()
        } else {
            String::new()
        };
        (self.out)(FromPlugin::Job {
            job: Job {
                id: item.id.clone(),
                title: item.title.clone(),
                dest,
                phase,
                done: item.done,
                total: item.total,
                note: note.into(),
                error: error.into(),
                link: item.what.clone(),
                file: entry.file.clone(),
                streamable: entry.streamable,
                rate: entry.last.rate,
                links: entry.last.links,
                map: entry.last.map.clone(),
                again,
            },
        });
    }

    /// Does a job that is over once more, with another link when there is one.
    pub fn again(self: &Arc<Self>, item: &str, link: &str) {
        let Ok(mut item) = serde_json::from_str::<Item>(item) else { return };
        let link = link.trim();
        if !link.is_empty() {
            if !is_link(link) {
                self.say(t("this is not a link", "это не ссылка"));
                return;
            }
            if let Some(dir) = &item.dir {
                http::move_state(&self.states(), &item.what, link, dir);
            }
            item.what = link.into();
        }
        (item.done, item.total, item.have) = (0, 0, None);
        if takes(&item.what) {
            self.add(vec![item]);
        }
    }

    /// Removes the unfinished files of a failed job.
    pub fn forget(&self, item: &str) {
        let Ok(item) = serde_json::from_str::<Item>(item) else { return };
        // It may be in the list again.
        if !lock(&self.state).entries.iter().any(|e| e.item.what == item.what) {
            http::forget(&self.states(), &item.what);
            torrent::forget(&item.what);
        }
    }

    fn schedule(self: &Arc<Self>) {
        let parallel = lock(&self.config).parallel;
        let mut state = lock(&self.state);
        if state.leaving {
            return;
        }
        let mut free = parallel.saturating_sub(state.entries.iter().filter(|e| e.ctl.is_some() && !e.sharing).count());
        for e in state.entries.iter_mut().filter(|e| e.ctl.is_none() && !e.item.paused) {
            if free == 0 {
                break;
            }
            free -= 1;
            let ctl = Arc::new(Ctl::default());
            e.ctl = Some(ctl.clone());
            self.tell(e, Phase::Running, "", "");
            let (queue, item) = (self.clone(), e.item.clone());
            std::thread::spawn(move || {
                let work = std::panic::AssertUnwindSafe(|| queue.work(&item, &ctl));
                let result = std::panic::catch_unwind(work).unwrap_or_else(|_| failed("internal error"));
                queue.ended(&item.id, result);
            });
        }
    }

    fn ended(self: &Arc<Self>, id: &str, result: Result<(), Stop>) {
        {
            let mut state = lock(&self.state);
            let leaving = state.leaving;
            let Some(ix) = state.entries.iter().position(|e| e.item.id == id) else { return };
            let entry = &mut state.entries[ix];
            (entry.ctl, entry.sharing) = (None, false);
            (entry.last.rate, entry.last.links) = (0, 0);
            if result.is_ok() {
                entry.item.done = entry.item.total;
            }
            let entry = &state.entries[ix];
            let over = match &result {
                Ok(()) => {
                    let note = match (entry.item.sum.is_empty(), entry.checked) {
                        (true, _) => "",
                        (_, true) => t("SHA-256 matches", "SHA-256 совпадает"),
                        // A video or a gallery is put together here.
                        _ => t("SHA-256 not checked: this is not one file from the site", "SHA-256 не проверена: это не один файл с сайта"),
                    };
                    self.tell(entry, Phase::Done, note, "");
                    true
                }
                Err(Stop::Cancelled) => {
                    self.tell(entry, Phase::Cancelled, "", "");
                    true
                }
                Err(Stop::Failed(e)) => {
                    self.tell(entry, Phase::Failed, "", e);
                    true
                }
                // Leaving, or already told to go on.
                Err(Stop::Paused) if leaving => false,
                Err(Stop::Paused) => {
                    self.tell(entry, if entry.item.paused { Phase::Paused } else { Phase::Queued }, "", "");
                    false
                }
            };
            if over {
                state.entries.remove(ix);
            }
            self.save(&state);
        }
        self.schedule();
        self.idle();
    }

    /// Tells FolderFox when there is nothing left to do.
    pub fn idle(&self) {
        let state = lock(&self.state);
        if state.entries.is_empty() && !state.leaving {
            (self.out)(FromPlugin::Idle { seen: self.seen.load(Ordering::SeqCst) });
        }
    }

    pub fn pause(self: &Arc<Self>, id: &str, on: bool) {
        {
            let mut state = lock(&self.state);
            let Some(e) = state.entries.iter_mut().find(|e| e.item.id == id) else { return };
            e.item.paused = on;
            match &e.ctl {
                Some(ctl) => ctl.pause.store(on, Ordering::Relaxed),
                None => self.tell(e, if on { Phase::Paused } else { Phase::Queued }, "", ""),
            }
            self.save(&state);
        }
        self.schedule();
    }

    pub fn cancel(self: &Arc<Self>, id: &str) {
        let waiting = {
            let mut state = lock(&self.state);
            let Some(ix) = state.entries.iter().position(|e| e.item.id == id) else { return };
            match &state.entries[ix].ctl {
                Some(ctl) => {
                    ctl.cancel.store(true, Ordering::Relaxed);
                    None
                }
                None => {
                    let e = state.entries.remove(ix);
                    self.save(&state);
                    Some(e)
                }
            }
        };
        if let Some(entry) = waiting {
            // The same link may be loading as something else.
            if !lock(&self.state).entries.iter().any(|e| e.item.what == entry.item.what) {
                http::forget(&self.states(), &entry.item.what);
                torrent::forget(&entry.item.what);
            }
            self.tell(&entry, Phase::Cancelled, "", "");
            self.idle();
        }
    }

    /// Stops everything, keeping the list for the next time.
    pub fn leave(&self) {
        {
            let mut state = lock(&self.state);
            state.leaving = true;
            for ctl in state.entries.iter().filter_map(|e| e.ctl.as_ref()) {
                ctl.pause.store(true, Ordering::Relaxed);
            }
            self.save(&state);
        }
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until && lock(&self.state).entries.iter().any(|e| e.ctl.is_some()) {
            std::thread::sleep(Duration::from_millis(30));
        }
        torrent::quit();
    }

    fn states(&self) -> PathBuf {
        self.data.join("parts")
    }

    fn progress(self: &Arc<Self>, id: &str, p: Progress, last: &Mutex<Option<Instant>>) {
        {
            let mut last = lock(last);
            if p.title.is_empty() && last.is_some_and(|l| l.elapsed() < Duration::from_millis(250)) {
                return;
            }
            *last = Some(Instant::now());
        }
        let mut state = lock(&self.state);
        let Some(e) = state.entries.iter_mut().find(|e| e.item.id == id) else { return };
        let room = p.sharing && !std::mem::replace(&mut e.sharing, p.sharing);
        if !p.title.is_empty() {
            e.item.title = p.title.clone();
        }
        if p.streamable {
            e.file = p.file.clone();
            e.streamable = e.file.is_some();
        } else if e.streamable {
            // Torrent streaming stopped: never keep a stale stream path.
            e.file = None;
            e.streamable = false;
        }
        (e.item.done, e.item.total) = (p.done, p.total);
        let note = p.note.clone();
        e.last = p;
        self.tell(e, Phase::Running, &note, "");
        drop(state);
        if room {
            self.schedule();
        }
    }

    fn work(self: &Arc<Self>, item: &Item, ctl: &Ctl) -> Result<(), Stop> {
        let last = Mutex::new(None);
        let report = |p: Progress| self.progress(&item.id, p, &last);
        let config = lock(&self.config).clone();
        let client = http::client(&config.proxy).map_err(Stop::Failed)?;
        let run = Run { queue: self, item, ctl, report: &report, config, client };
        run.go()
    }
}

/// Something the list may hold.
pub fn takes(what: &str) -> bool {
    is_link(what) || (Path::new(what).is_absolute() && what.to_lowercase().ends_with(".torrent"))
}

fn first_title(item: &Item) -> String {
    if item.kind == Kind::Tools {
        return t("Updating the programs", "Обновление программ").into();
    }
    if let Some(q) = item.what.strip_prefix("magnet:?") {
        let name = q.split('&').find_map(|p| p.strip_prefix("dn=")).map(|n| unpercent(&n.replace('+', " ")));
        return name.unwrap_or_else(|| t("Torrent", "Торрент").into());
    }
    let last = item.what.split(['?', '#']).next().unwrap_or("").trim_end_matches(['/', '\\']);
    let last = unpercent(last.rsplit(['/', '\\']).next().unwrap_or(""));
    if !item.name.is_empty() {
        safe_name(&item.name)
    } else if last.contains('.') {
        last
    } else {
        item.what.split_once("://").map_or(item.what.as_str(), |(_, r)| r).chars().take(80).collect()
    }
}

/// One running download.
struct Run<'a> {
    queue: &'a Queue,
    item: &'a Item,
    ctl: &'a Ctl,
    report: Report<'a>,
    config: Config,
    client: ureq::Agent,
}

impl Run<'_> {
    fn tool(&self, tool: Tool, fresh: bool) -> Result<PathBuf, Stop> {
        tools::ensure(tool, &self.queue.data.join("tools"), &self.client, fresh, self.ctl, self.report)
    }

    fn folder(&self, group: Option<&str>) -> PathBuf {
        let dir = self.item.dir.clone().unwrap_or_else(|| self.config.folder(&self.item.what, group));
        if let Some(e) = lock(&self.queue.state).entries.iter_mut().find(|e| e.item.id == self.item.id) {
            e.dest = Some(dir.clone());
        }
        dir
    }

    fn go(&self) -> Result<(), Stop> {
        let what = self.item.what.as_str();
        if self.item.kind == Kind::Tools {
            for tool in [Tool::YtDlp, Tool::GalleryDl, Tool::Deno] {
                self.tool(tool, true)?;
            }
            return Ok(());
        }
        let lower = what.get(..7).unwrap_or("").to_lowercase();
        if !lower.starts_with("http") {
            return self.torrent();
        }
        match self.item.kind {
            Kind::File => self.file(true).map(|_| ()),
            Kind::Video | Kind::Audio => self.video(),
            Kind::Pictures | Kind::Account | Kind::Everything => self.pictures(),
            _ => match sites::site_of(what) {
                Some(Site::Video) => self.video(),
                Some(Site::Pictures) => self.either(Self::pictures, Self::video),
                None if sites::is_stream(what) => self.video(),
                None => match self.file(false)? {
                    http::Outcome::Saved(_) => Ok(()),
                    http::Outcome::Page => self.either(Self::video, Self::pictures),
                },
            },
        }
    }

    /// The second way when the first one fails; its reason is the one to tell.
    fn either(
        &self,
        first: fn(&Self) -> Result<(), Stop>,
        second: fn(&Self) -> Result<(), Stop>,
    ) -> Result<(), Stop> {
        match first(self) {
            Err(Stop::Failed(why)) => second(self).map_err(|e| if let Stop::Failed(_) = e { Stop::Failed(why) } else { e }),
            other => other,
        }
    }

    fn file(&self, pages: bool) -> Result<http::Outcome, Stop> {
        let item = self.item;
        // Stopped while the sum was counted.
        if let Some(path) = item.have.clone().filter(|p| p.is_file()) {
            self.entry(|e| e.dest = path.parent().map(PathBuf::from));
            self.saved(&path);
            self.check(&path)?;
            return Ok(http::Outcome::Saved(path));
        }
        let from = host(&item.what);
        let secure = item.what.to_lowercase().starts_with("https://");
        let cookies = item.cookies.iter().filter(|c| {
            c.is_clean()
                && !c.value.contains(';')
                && (secure || !c.secure)
                && on_site(&from, c.domain.trim_start_matches('.').trim_start_matches("www."))
        });
        let request = http::Request {
            url: item.what.clone(),
            referer: item.referer.clone(),
            agent: item.agent.clone(),
            cookies: cookies.map(|c| format!("{}={}", c.name, c.value)).collect::<Vec<_>>().join("; "),
            name: item.name.clone(),
            strict: false,
        };
        let states = self.queue.states();
        std::fs::create_dir_all(&states)?;
        let folder = |name: &str| self.folder(group(name));
        let options = http::Options {
            client: &self.client,
            connections: self.config.connections,
            limit: &self.queue.limit,
            states: &states,
            folder: &folder,
            pages,
            hosts: &self.queue.hosts,
        };
        let outcome = http::download(&request, &options, self.ctl, self.report)?;
        if let http::Outcome::Saved(path) = &outcome {
            self.saved(path);
            self.check(path)?;
        }
        Ok(outcome)
    }

    /// Compares the file with the sum given, if any.
    fn check(&self, path: &Path) -> Result<(), Stop> {
        if self.item.sum.is_empty() {
            return Ok(());
        }
        self.entry(|e| e.item.have = Some(path.to_path_buf()));
        let found = http::sha256(path, self.ctl, self.report)?;
        if found != self.item.sum {
            return failed(format!(
                "{} {found}",
                t(
                    "the file is saved, but it is not the expected one. Its SHA-256:",
                    "файл сохранён, но это не тот, что ожидался. Его SHA-256:",
                )
            ));
        }
        self.entry(|e| e.checked = true);
        Ok(())
    }

    fn entry(&self, change: impl FnOnce(&mut Entry)) {
        if let Some(e) = lock(&self.queue.state).entries.iter_mut().find(|e| e.item.id == self.item.id) {
            change(e);
        }
    }

    fn saved(&self, path: &Path) {
        if let Some(e) = lock(&self.queue.state).entries.iter_mut().find(|e| e.item.id == self.item.id) {
            e.file = Some(path.to_path_buf());
            e.streamable = false;
        }
    }

    fn quality(&self) -> &str {
        match self.item.quality.as_str() {
            _ if self.item.kind == Kind::Audio => "audio",
            "" => &self.config.quality,
            own => own,
        }
    }

    fn site_task<'b>(&'b self, (url, stream): (&'b str, bool), dir: &'b Path, scripts: Option<(&'b str, PathBuf)>) -> sites::Task<'b> {
        sites::Task {
            url,
            stream,
            name: if stream { &self.item.name } else { "" },
            dir,
            quality: self.quality(),
            playlist: self.item.playlist,
            cookies: &self.item.cookies,
            agent: &self.item.agent,
            referer: &self.item.referer,
            proxy: &self.config.proxy,
            rate: self.config.rate,
            data: &self.queue.data,
            ffmpeg: self.queue.ffmpeg.as_deref(),
            scripts,
        }
    }

    /// The page through yt-dlp, or the stream the browser saw there: first
    /// the page where yt-dlp knows the site.
    fn video(&self) -> Result<(), Stop> {
        let page: fn(&Self) -> Result<(), Stop> = |run| run.video_at(&run.item.what, sites::is_stream(&run.item.what));
        let stream: fn(&Self) -> Result<(), Stop> = |run| run.video_at(&run.item.stream, true);
        if self.item.stream.is_empty() {
            page(self)
        } else if self.item.stream == self.item.what {
            stream(self)
        } else if sites::site_of(&self.item.what).is_some() {
            self.either(page, stream)
        } else {
            self.either(stream, page)
        }
    }

    fn video_at(&self, url: &str, stream: bool) -> Result<(), Stop> {
        let program = self.tool(Tool::YtDlp, false)?;
        let scripts = if sites::needs_scripts(url) {
            let deno = match tools::in_path("deno") {
                Some(p) => p,
                None => self.tool(Tool::Deno, false)?,
            };
            Some(("deno", deno))
        } else {
            None
        };
        let audio = self.quality() == "audio";
        let dir = self.folder(Some(if audio { t("Music", "Музыка") } else { t("Video", "Видео") }));
        if let Some(path) = sites::video(&program, &self.site_task((url, stream), &dir, scripts), self.ctl, self.report)? {
            self.saved(&path);
        }
        Ok(())
    }

    fn pictures(&self) -> Result<(), Stop> {
        let program = self.tool(Tool::GalleryDl, false)?;
        let dir = self.folder(Some(t("Pictures", "Картинки")));
        let whole = matches!(self.item.kind, Kind::Account | Kind::Everything);
        let account = sites::account_of(&self.item.what).filter(|_| whole);
        let url = account.as_deref().unwrap_or(&self.item.what);
        let only = self.item.kind == Kind::Account;
        if let Some(last) = sites::pictures(&program, &self.site_task((url, false), &dir, None), only, self.ctl, self.report)? {
            self.saved(&last);
        }
        Ok(())
    }

    fn torrent(&self) -> Result<(), Stop> {
        let program = self.tool(Tool::Aria2, false)?;
        let ftp = self.item.what.to_lowercase().starts_with("ftp:");
        let dir = self.folder((!ftp).then(|| t("Torrents", "Торренты")));
        let task = torrent::Task {
            what: &self.item.what,
            dir: &dir,
            rate: self.config.rate,
            seed: self.config.seed,
            complete: self.item.total > 0 && self.item.done >= self.item.total,
            proxy: &self.config.proxy,
        };
        torrent::run(&program, &self.queue.data, &task, self.ctl, self.report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    struct Bench {
        dir: PathBuf,
        queue: Arc<Queue>,
        rx: mpsc::Receiver<FromPlugin>,
    }

    fn bench(name: &str, parallel: usize) -> Bench {
        let dir = std::env::temp_dir().join(format!("folderfox-queue-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (queue, rx) = open(&dir, parallel);
        Bench { dir, queue, rx }
    }

    fn open(dir: &Path, parallel: usize) -> (Arc<Queue>, mpsc::Receiver<FromPlugin>) {
        let (tx, rx) = mpsc::channel();
        let config = Config { base: dir.join("out"), parallel, connections: 2, ..Default::default() };
        (Queue::new(dir.to_path_buf(), None, config, move |m| drop(tx.send(m))), rx)
    }

    /// A server that answers every request with `body`, `wait` after it came.
    fn serve(wait: Duration) -> String {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                std::thread::spawn(move || {
                    let mut stream = stream.unwrap();
                    let _ = stream.read(&mut [0; 4096]);
                    std::thread::sleep(wait);
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
                });
            }
        });
        url
    }

    fn link(url: String) -> Item {
        Item { what: url, ..Default::default() }
    }

    fn phases(rx: &mpsc::Receiver<FromPlugin>) -> Vec<Phase> {
        let mut out = Vec::new();
        while let Ok(m) = rx.recv_timeout(Duration::from_secs(10)) {
            match m {
                FromPlugin::Job { job } if out.last() != Some(&job.phase) => out.push(job.phase),
                FromPlugin::Idle { .. } => break,
                _ => {}
            }
        }
        out
    }

    #[test]
    fn a_download_runs_through_and_leaves_no_list() {
        let b = bench("run", 2);
        let url = serve(Duration::ZERO);
        // The same link twice is one download.
        b.queue.add(vec![link(format!("{url}/a.zip")), link(format!("{url}/a.zip"))]);
        assert_eq!(phases(&b.rx), [Phase::Queued, Phase::Running, Phase::Done]);
        assert_eq!(std::fs::read(b.dir.join("out/a.zip")).unwrap(), b"ok");
        assert!(!b.dir.join(RESUME_FILE).exists() && !b.dir.join("queue.json").exists());
        std::fs::remove_dir_all(b.dir).unwrap();
    }

    #[test]
    fn the_list_survives_a_restart_without_cookies() {
        let b = bench("restart", 1);
        let url = serve(Duration::from_millis(400));
        let cookie = Cookie { domain: "127.0.0.1".into(), name: "n".into(), value: "hidden".into(), ..Default::default() };
        let first = Item { cookies: vec![cookie], ..link(format!("{url}/a.zip")) };
        b.queue.add(vec![first, link(format!("{url}/b.zip"))]);
        std::thread::sleep(Duration::from_millis(100));
        b.queue.leave();
        assert!(b.dir.join(RESUME_FILE).exists());
        assert!(!std::fs::read_to_string(b.dir.join("queue.json")).unwrap().contains("hidden"));
        let (again, rx) = open(&b.dir, 2);
        again.load();
        assert_eq!(phases(&rx).last(), Some(&Phase::Done));
        assert!(b.dir.join("out/a.zip").exists() && b.dir.join("out/b.zip").exists());
        std::fs::remove_dir_all(b.dir).unwrap();
    }

    #[test]
    fn waiting_ones_pause_and_cancel() {
        let b = bench("pause", 1);
        let url = serve(Duration::from_millis(300));
        let item = |n: &str| Item { id: n.into(), ..link(format!("{url}/{n}.zip")) };
        b.queue.add(vec![item("1"), item("2"), item("3")]);
        b.queue.pause("2", true);
        b.queue.cancel("3");
        std::thread::sleep(Duration::from_millis(900));
        assert!(b.dir.join("out/1.zip").exists() && !b.dir.join("out/2.zip").exists());
        b.queue.pause("2", false);
        phases(&b.rx);
        assert!(b.dir.join("out/2.zip").exists() && !b.dir.join("out/3.zip").exists());
        std::fs::remove_dir_all(b.dir).unwrap();
    }

    #[test]
    fn a_wrong_sum_is_told_and_can_be_tried_again() {
        let b = bench("sum", 1);
        let url = serve(Duration::ZERO);
        b.queue.add(vec![Item { sum: "0".repeat(64), ..link(format!("{url}/a.zip")) }]);
        let mut last = None;
        while let Ok(FromPlugin::Job { job }) = b.rx.recv_timeout(Duration::from_secs(10)) {
            last = Some(job);
        }
        let job = last.unwrap();
        let sum = "2689367b205c16ce32ed4200942b8b8b1e262dfc70d9bc9fbc77c49699a4f1df"; // "ok"
        assert!(job.phase == Phase::Failed && job.error.ends_with(sum), "{job:?}");
        // Nothing is lost, and with the right sum all is well.
        assert!(b.dir.join("out/a.zip").exists());
        b.queue.again(&job.again.replace(&"0".repeat(64), sum), &format!("{url}/b.zip"));
        assert_eq!(phases(&b.rx).last(), Some(&Phase::Done));
        assert!(b.dir.join("out/b.zip").exists());
        // Stopped while the sum was counted: the file is not loaded once more.
        let have = Some(b.dir.join("out/b.zip"));
        b.queue.add(vec![Item { sum: sum.into(), have, ..link(format!("{url}/c.zip")) }]);
        let mut last = None;
        while let Ok(m) = b.rx.recv_timeout(Duration::from_secs(5)) {
            if let FromPlugin::Job { job } = m {
                last = Some(job);
            }
        }
        let job = last.unwrap();
        assert!(job.phase == Phase::Done && job.note.contains("SHA-256") && job.dest.ends_with("out"), "{job:?}");
        assert!(!b.dir.join("out/c.zip").exists());
        std::fs::remove_dir_all(b.dir).unwrap();
    }

    #[test]
    fn streamable_progress_only_from_torrent_and_clears_stale_file() {
        let b = bench("streamable", 1);
        let item = Item { id: "s".into(), paused: true, ..link("https://example.org/a".into()) };
        b.queue.add(vec![item]);
        while let Ok(m) = b.rx.try_recv() {
            if let FromPlugin::Job { job } = m {
                assert!(!job.streamable, "{job:?}");
            }
        }
        let video = b.dir.join("movie.mp4");
        b.queue.progress(
            "s",
            Progress { file: Some(video.clone()), streamable: true, done: 8 << 20, total: 16 << 20, ..Default::default() },
            &Mutex::new(None),
        );
        match b.rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            FromPlugin::Job { job } => {
                assert!(job.streamable && job.file.as_ref() == Some(&video), "{job:?}");
            }
            other => panic!("unexpected {other:?}"),
        }
        // Streaming ended: the stale path must be forgotten and streamable cleared.
        b.queue.progress(
            "s",
            Progress { done: 9 << 20, total: 16 << 20, ..Default::default() },
            &Mutex::new(None),
        );
        match b.rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            FromPlugin::Job { job } => {
                assert!(!job.streamable && job.file.is_none(), "{job:?}");
            }
            other => panic!("unexpected {other:?}"),
        }
        // A finished HTTP file is never marked streamable while it is checked.
        b.queue.progress(
            "s",
            Progress { title: "x".into(), ..Default::default() },
            &Mutex::new(None),
        );
        {
            let mut state = lock(&b.queue.state);
            let e = state.entries.iter_mut().find(|e| e.item.id == "s").unwrap();
            e.file = Some(b.dir.join("out/a.zip"));
            e.streamable = false;
        }
        b.queue.progress(
            "s",
            Progress { file: None, streamable: false, done: 1, total: 2, ..Default::default() },
            &Mutex::new(None),
        );
        while let Ok(m) = b.rx.try_recv() {
            if let FromPlugin::Job { job } = m {
                assert!(!job.streamable);
            }
        }
        {
            let state = lock(&b.queue.state);
            let e = state.entries.iter().find(|e| e.item.id == "s").unwrap();
            assert!(!e.streamable && e.file.as_ref().is_some_and(|p| p.ends_with("out/a.zip")));
        }
        std::fs::remove_dir_all(b.dir).unwrap();
    }

    #[test]
    fn first_titles() {
        assert_eq!(first_title(&link("magnet:?xt=urn:btih:0&dn=My+%D1%84".into())), "My ф");
        assert_eq!(first_title(&link("https://a.example/x/b%20c.zip?d=1".into())), "b c.zip");
        assert_eq!(first_title(&link("https://a.example/watch?v=1".into())), "a.example/watch?v=1");
        assert!(takes("magnet:?xt=1") && !takes("/etc/passwd") && !takes("x.torrent"));
    }
}
