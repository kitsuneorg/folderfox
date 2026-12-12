//! Video and gallery sites through yt-dlp and gallery-dl.

use std::io::{BufRead as _, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::common::*;
use crate::tools;

/// Sites whose links go to yt-dlp without looking at them first.
const VIDEO: [&str; 24] = [
    "youtube.com", "youtu.be", "vimeo.com", "dailymotion.com", "twitch.tv", "tiktok.com", "rutube.ru", "vkvideo.ru",
    "ok.ru", "dzen.ru", "bilibili.com", "nicovideo.jp", "soundcloud.com", "bandcamp.com", "mixcloud.com",
    "streamable.com", "odysee.com", "rumble.com", "coub.com", "ted.com", "kick.com", "facebook.com", "fb.watch",
    "archive.org",
];
/// Sites of pictures, for gallery-dl.
const PICTURES: [&str; 20] = [
    "pixiv.net", "deviantart.com", "artstation.com", "danbooru.donmai.us", "gelbooru.com", "safebooru.org",
    "e621.net", "imgur.com", "flickr.com", "tumblr.com", "pinterest.com", "instagram.com", "twitter.com", "x.com",
    "bsky.app", "reddit.com", "mangadex.org", "wallhaven.cc", "yande.re", "konachan.com",
];
const MARK: &str = "@folderfox@";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    Video,
    Pictures,
}

pub fn site_of(url: &str) -> Option<Site> {
    let host = host(url);
    if VIDEO.iter().any(|s| on_site(&host, s)) {
        Some(Site::Video)
    } else if PICTURES.iter().any(|s| on_site(&host, s)) {
        Some(Site::Pictures)
    } else {
        None
    }
}

/// The list of the pieces of a video (HLS or DASH), not a file.
pub fn is_stream(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or("").to_lowercase();
    path.starts_with("http") && [".m3u8", ".mpd"].iter().any(|e| path.ends_with(e))
}

/// The page with everything an account has posted, out of a link to the
/// account or to one of its posts. `None` where only gallery-dl may know.
pub fn account_of(url: &str) -> Option<String> {
    let host = host(url);
    let path = url.split_once("://")?.1.split(['?', '#']).next()?;
    let mut parts = path.split('/').skip(1).filter(|p| !p.is_empty());
    let (first, second) = (parts.next()?, parts.next());
    let on = |sites: &[&str]| sites.iter().any(|s| on_site(&host, s));
    let not = |words: &[&str]| !words.contains(&first);
    if on(&["twitter.com", "x.com"]) && not(&["i", "home", "explore", "search", "settings", "notifications", "messages", "hashtag", "intent"]) {
        Some(format!("https://x.com/{first}/media"))
    } else if on(&["bsky.app"]) && first == "profile" {
        Some(format!("https://bsky.app/profile/{}/media", second?))
    } else if on(&["instagram.com"]) && not(&["p", "reel", "reels", "tv", "stories", "explore", "accounts", "direct"]) {
        Some(format!("https://www.instagram.com/{first}/posts/"))
    } else if on(&["deviantart.com"]) && not(&["tag", "search", "settings", "watch", "popular"]) {
        Some(format!("https://www.deviantart.com/{first}/gallery/all"))
    } else if on(&["reddit.com"]) && matches!(first, "user" | "u") {
        Some(format!("https://www.reddit.com/user/{}/submitted/", second?))
    } else if on(&["flickr.com"]) && first == "photos" {
        Some(format!("https://www.flickr.com/photos/{}/", second?))
    } else {
        None
    }
}

/// yt-dlp needs a JavaScript engine there.
pub fn needs_scripts(url: &str) -> bool {
    let host = host(url);
    on_site(&host, "youtube.com") || host == "youtu.be"
}

/// A cookie of the browser, as the extension sends it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Cookie {
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    pub expiration_date: f64,
    pub name: String,
    pub value: String,
}

impl Cookie {
    /// Nothing in it can start a new line or field.
    pub fn is_clean(&self) -> bool {
        let clean = |s: &str| !s.chars().any(char::is_control);
        !self.name.is_empty() && clean(&self.domain) && clean(&self.path) && clean(&self.name) && clean(&self.value)
    }
}

/// The file format both programs read.
fn cookie_file(cookies: &[Cookie]) -> String {
    let mut out = String::from("# Netscape HTTP Cookie File\n");
    let flag = |b: bool| if b { "TRUE" } else { "FALSE" };
    for c in cookies.iter().filter(|c| c.is_clean()) {
        let domain = c.domain.trim_start_matches('.');
        let dot = if c.host_only { "" } else { "." };
        let (sub, secure, until) = (flag(!c.host_only), flag(c.secure), c.expiration_date.max(0.) as u64);
        out += &format!("{dot}{domain}\t{sub}\t{}\t{secure}\t{until}\t{}\t{}\n", c.path, c.name, c.value);
    }
    out
}

/// What to get from a site and how.
pub struct Task<'a> {
    pub url: &'a str,
    /// The link is the list of a video's pieces.
    pub stream: bool,
    /// Name for the file; empty = the title on the page.
    pub name: &'a str,
    pub dir: &'a Path,
    /// "best", "1080", "720" or "audio".
    pub quality: &'a str,
    /// The whole playlist a link belongs to.
    pub playlist: bool,
    pub cookies: &'a [Cookie],
    pub agent: &'a str,
    pub referer: &'a str,
    pub proxy: &'a str,
    /// Bytes per second, 0 = any.
    pub rate: u64,
    /// Folder for a short-lived cookie file.
    pub data: &'a Path,
    pub ffmpeg: Option<&'a Path>,
    /// Engine for YouTube's scripts: its name and program.
    pub scripts: Option<(&'a str, PathBuf)>,
}

/// Holds the cookies while a program reads them, then removes them.
struct CookieFile(Option<PathBuf>);

impl CookieFile {
    fn new(task: &Task) -> std::io::Result<Self> {
        if task.cookies.is_empty() {
            return Ok(Self(None));
        }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = task.data.join(format!("cookies-{}-{n}.txt", std::process::id()));
        write_private(&path, cookie_file(task.cookies).as_bytes())?;
        Ok(Self(Some(path)))
    }
}

impl Drop for CookieFile {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

enum Line {
    Out(String),
    Err(String),
}

fn read_lines(from: impl Read + Send + 'static, wrap: fn(String) -> Line, tx: mpsc::Sender<Line>) {
    std::thread::spawn(move || {
        let mut from = BufReader::new(from);
        let mut buf = Vec::new();
        while matches!(from.by_ref().take(64 * 1024).read_until(b'\n', &mut buf), Ok(n) if n > 0) {
            let line = String::from_utf8_lossy(&buf).trim_end().to_string();
            buf.clear();
            if tx.send(wrap(line)).is_err() {
                return;
            }
        }
    });
}

/// Runs a program, passing on its output. The last error it printed is the
/// reason when it fails.
fn run(mut cmd: Command, ctl: &Ctl, mut each: impl FnMut(&str)) -> Result<(), Stop> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let (tx, rx) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        read_lines(out, Line::Out, tx.clone());
    }
    if let Some(err) = child.stderr.take() {
        read_lines(err, Line::Err, tx);
    }
    let mut problem = String::new();
    loop {
        if let Some(stop) = ctl.stop() {
            tools::end(&mut child);
            return Err(stop);
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Line::Out(line)) => each(&line),
            Ok(Line::Err(line)) => {
                if let Some(text) = error_of(&line) {
                    problem = text;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else if problem.is_empty() {
        failed(format!("{} {}", t("the program ended with code", "программа завершилась с кодом"), status.code().unwrap_or(-1)))
    } else {
        failed(problem)
    }
}

/// "ERROR: [youtube] abc: Video unavailable" or "[pixiv][error] ...".
fn error_of(line: &str) -> Option<String> {
    let text = line.strip_prefix("ERROR: ").or_else(|| line.split_once("[error] ").map(|(_, t)| t))?;
    let text = text.split("; please report this issue").next().unwrap_or(text);
    Some(text.chars().take(250).collect())
}

fn wants_login(error: &str) -> bool {
    let e = error.to_lowercase();
    ["login", "log in", "auth", "cookies", "401", "403", "logged"].iter().any(|w| e.contains(w))
}

/// Arguments of yt-dlp.
fn video_args(task: &Task, cookies: Option<&Path>) -> Vec<String> {
    let mut a: Vec<String> = ["--ignore-config", "--no-update", "--newline", "--progress", "--no-simulate", "--no-colors"]
        .map(String::from)
        .to_vec();
    let mut add = |args: &[&str]| a.extend(args.iter().map(|s| s.to_string()));
    let dir = task.dir.to_string_lossy();
    add(&["--progress-template", &format!("download:{MARK}p %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s %(progress.speed)s")]);
    add(&["--progress-template", &format!("postprocess:{MARK}w")]);
    add(&["--print", &format!("before_dl:{MARK}t %(title)j")]);
    add(&["--print", &format!("after_move:{MARK}f %(filepath)j")]);
    let output = if task.name.is_empty() { "%(title).150B [%(id)s].%(ext)s".into() } else { own_name(task) };
    add(&["--paths", &dir, "--output", &output, "--no-mtime"]);
    add(&["--retries", "10", "--fragment-retries", "10", "--concurrent-fragments", "4"]);
    if cfg!(windows) {
        add(&["--windows-filenames"]);
    }
    add(&[if task.playlist { "--yes-playlist" } else { "--no-playlist" }]);
    let height = task.quality.parse::<u32>().ok();
    match (task.quality, task.ffmpeg) {
        ("audio", Some(_)) => add(&["--format", "ba/b", "--extract-audio", "--audio-quality", "0"]),
        ("audio", None) => add(&["--format", "ba/b"]),
        (_, Some(_)) => {
            add(&["--format", "bv*+ba/b", "--merge-output-format", "mp4/mkv"]);
            if let Some(h) = height {
                add(&["--format-sort", &format!("res:{h}")]);
            }
        }
        // Without ffmpeg picture and sound cannot be put together.
        (_, None) => {
            add(&["--format", "b/bv*+ba"]);
            if let Some(h) = height {
                add(&["--format-sort", &format!("res:{h}")]);
            }
        }
    }
    if let Some(f) = task.ffmpeg {
        add(&["--ffmpeg-location", &f.to_string_lossy()]);
    }
    if let Some((name, path)) = &task.scripts {
        add(&["--js-runtimes", &format!("{name}:{}", path.display())]);
    }
    if let Some(c) = cookies {
        add(&["--cookies", &c.to_string_lossy()]);
    }
    if !task.agent.is_empty() && (cookies.is_some() || task.stream) {
        add(&["--user-agent", task.agent]);
    }
    match origin(task.referer).filter(|_| task.stream) {
        // What a browser tells the server of a player.
        Some(site) => add(&["--referer", &format!("{site}/"), "--add-headers", &format!("Origin:{site}")]),
        None if !task.referer.is_empty() => add(&["--referer", task.referer]),
        None => {}
    }
    // Signed playlists (Fansly, CloudFront and the like) list their parts
    // without the signature; the site's player adds the playlist's query to
    // every request, so yt-dlp must too, or each part answers 403.
    if task.stream && task.url.split('#').next().is_some_and(|u| u.contains('?')) {
        add(&["--extractor-args", "generic:fragment_query;variant_query"]);
    }
    if task.rate > 0 {
        add(&["--limit-rate", &task.rate.to_string()]);
    }
    // Whatever the link is, it is not an option.
    add(&["--", task.url]);
    a
}

/// "https://a.example/x" → "https://a.example".
fn origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let site = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    (matches!(scheme, "http" | "https") && !site.is_empty()).then(|| format!("{scheme}://{site}"))
}

/// The template for a file of this very name, or "name (1)" when one is there.
fn own_name(task: &Task) -> String {
    let mut name = safe_name(task.name);
    while name.len() > 150 {
        name.pop();
    }
    let there: Vec<PathBuf> =
        std::fs::read_dir(task.dir).into_iter().flatten().flatten().map(|e| e.file_name().into()).collect();
    let taken = |n: &str| there.iter().any(|f| f.file_stem().is_some_and(|s| s.eq_ignore_ascii_case(n)));
    let free = std::iter::once(name.clone()).chain((1..).map(|i| format!("{name} ({i})"))).find(|n| !taken(n));
    format!("{}.%(ext)s", free.unwrap_or(name).replace('%', "%%"))
}

/// Both tools read these. A proxy may hold a password, and a command line can
/// be read by every user of the computer.
fn proxy(cmd: &mut std::process::Command, proxy: &str) {
    if proxy.is_empty() {
        return;
    }
    for name in ["http_proxy", "https_proxy", "all_proxy"] {
        cmd.env(name, proxy).env(name.to_uppercase(), proxy);
    }
    cmd.env_remove("no_proxy").env_remove("NO_PROXY");
}

fn number(text: Option<&str>) -> f64 {
    text.and_then(|t| t.parse().ok()).unwrap_or(0.)
}

/// Returns the file, or the last one of a playlist.
pub fn video(program: &Path, task: &Task, ctl: &Ctl, report: Report) -> Result<Option<PathBuf>, Stop> {
    std::fs::create_dir_all(task.dir)?;
    let cookies = CookieFile::new(task)?;
    let mut cmd = tools::command(program);
    cmd.args(video_args(task, cookies.0.as_deref())).current_dir(task.data);
    proxy(&mut cmd, task.proxy);
    cmd.env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1");
    report(Progress { note: t("looking at the page", "смотрю страницу").into(), ..Default::default() });
    let (mut seen, mut file) = (0, None);
    run(cmd, ctl, |line| {
        let Some(line) = line.strip_prefix(MARK) else { return };
        // As JSON: a title with a line break must not pass for another line.
        let text = |json: &str| serde_json::from_str::<String>(json).unwrap_or_default();
        if let Some(title) = line.strip_prefix("t ") {
            seen += 1;
            let title = if task.name.is_empty() { text(title) } else { task.name.into() };
            report(Progress { title, ..Default::default() });
        } else if let Some(path) = line.strip_prefix("f ") {
            file = Some(PathBuf::from(text(path))).filter(|p| p.is_absolute() && p.is_file());
        } else if let Some(p) = line.strip_prefix("p ") {
            let mut parts = p.split(' ');
            let done = number(parts.next());
            let (exact, guess) = (number(parts.next()), number(parts.next()));
            let total = if exact > 0. { exact } else { guess.max(done) };
            let rate = number(parts.next());
            let note = speed_note(rate, (total - done) as u64);
            report(Progress { done: done as u64, total: total as u64, note, rate: rate as u64, ..Default::default() });
        } else if line == "w" {
            report(Progress { note: t("putting together", "собираю файл").into(), ..Default::default() });
        }
    })?;
    if seen == 0 && task.playlist {
        return failed(t("nothing to download there", "там нечего скачивать"));
    }
    Ok(file)
}

/// Only pictures, for `--filter`. The type of some files is known late.
const ONLY_PICTURES: &str =
    "(extension or '').lower() in ('', 'jpg', 'jpeg', 'png', 'webp', 'gif', 'avif', 'heic', 'bmp', 'tif', 'tiff', 'jxl')";

/// Returns the last file.
pub fn pictures(program: &Path, task: &Task, only: bool, ctl: &Ctl, report: Report) -> Result<Option<PathBuf>, Stop> {
    std::fs::create_dir_all(task.dir)?;
    let cookies = CookieFile::new(task)?;
    let mut cmd = tools::command(program);
    cmd.current_dir(task.data).env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1");
    cmd.arg("--config-ignore").args(["-o", "proxy-env=true"]).arg("--no-input").arg("--no-colors").arg("--destination").arg(task.dir);
    if let Some(c) = &cookies.0 {
        cmd.arg("--cookies").arg(c);
        if !task.agent.is_empty() {
            cmd.args(["--user-agent", task.agent]);
        }
    }
    proxy(&mut cmd, task.proxy);
    if task.rate > 0 {
        cmd.args(["--limit-rate", &task.rate.to_string()]);
    }
    if only {
        cmd.args(["--filter", ONLY_PICTURES]);
    }
    cmd.args(["--", task.url]);
    let title = task.url.split_once("://").map_or(task.url, |(_, r)| r).to_string();
    let note = t("looking at the page", "смотрю страницу").to_string();
    report(Progress { title, note, ..Default::default() });
    let (mut fresh, mut old, mut last) = (0u32, 0u32, None);
    let end = run(cmd, ctl, |line| {
        // One line per file; "# " marks those that were there already.
        let path = line.strip_prefix("# ").unwrap_or(line).trim();
        if path.is_empty() {
            return;
        }
        *(if line.starts_with("# ") { &mut old } else { &mut fresh }) += 1;
        last = Some(PathBuf::from(path)).filter(|p| p.is_absolute()).or(last.take());
        let mut note = format!("{}: {fresh}", t("files", "файлов"));
        if old > 0 {
            note += &format!(" · {}: {old}", t("there already", "уже были"));
        }
        report(Progress { note, ..Default::default() });
    });
    match end {
        Err(Stop::Failed(e)) if task.cookies.is_empty() && wants_login(&e) => {
            return failed(format!("{e}. {}", t(
                "Sign in to the site in the browser and send the page from the extension with “Send the cookies of the site too” on",
                "Войдите на сайт в браузере и отправьте страницу из расширения, включив «Передавать и cookies сайта»",
            )));
        }
        end => end?,
    }
    if fresh + old == 0 {
        return failed(t("no pictures found there", "картинок там не нашлось"));
    }
    Ok(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task<'a>(dir: &'a Path, quality: &'a str) -> Task<'a> {
        Task {
            url: "--exec=calc",
            stream: false,
            name: "",
            dir,
            quality,
            playlist: false,
            cookies: &[],
            agent: "",
            referer: "",
            proxy: "",
            rate: 0,
            data: dir,
            ffmpeg: None,
            scripts: None,
        }
    }

    #[test]
    fn links_find_their_program() {
        assert_eq!(site_of("https://m.youtube.com/watch?v=1"), Some(Site::Video));
        assert_eq!(site_of("https://www.pixiv.net/artworks/1"), Some(Site::Pictures));
        assert_eq!(site_of("https://example.com/youtube.com"), None);
        assert!(needs_scripts("https://youtu.be/1") && !needs_scripts("https://vimeo.com/1"));
    }

    #[test]
    fn accounts_are_found_from_their_posts() {
        for (from, to) in [
            ("https://x.com/someone", Some("https://x.com/someone/media")),
            ("https://twitter.com/someone/status/12/photo/1?s=20", Some("https://x.com/someone/media")),
            ("https://x.com/i/bookmarks", None),
            ("https://bsky.app/profile/a.example/post/3k", Some("https://bsky.app/profile/a.example/media")),
            ("https://www.instagram.com/someone/?hl=en", Some("https://www.instagram.com/someone/posts/")),
            ("https://www.instagram.com/p/AbC/", None),
            ("https://old.reddit.com/u/someone", Some("https://www.reddit.com/user/someone/submitted/")),
            ("https://www.pixiv.net/users/1", None),
            ("https://x.com/", None),
        ] {
            assert_eq!(account_of(from).as_deref(), to, "{from}");
        }
        assert!(wants_login("AuthRequired: authenticated cookies needed") && !wants_login("not found"));
    }

    #[test]
    fn a_link_is_never_an_option() {
        let args = video_args(&task(Path::new("/d"), "720"), None);
        assert_eq!(args[args.len() - 2..], ["--", "--exec=calc"]);
        assert!(args.windows(2).any(|w| w == ["--format-sort", "res:720"]));
        assert!(args.iter().any(|a| a == "--no-playlist"));
    }

    #[test]
    fn a_stream_gets_the_name_of_its_page() {
        let dir = std::env::temp_dir().join(format!("folderfox-stream-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stream = Task {
            url: "https://cdn.example/a/master.M3U8?t=1",
            stream: true,
            name: "100% real: part 1",
            referer: "https://site.example/watch?v=1",
            agent: "Browser",
            ..task(&dir, "best")
        };
        let has = |args: &[String], a: &str, b: &str| args.windows(2).any(|w| w[0] == a && w[1] == b);
        let args = video_args(&stream, None);
        assert!(has(&args, "--output", "100%% real_ part 1.%(ext)s"), "{args:?}");
        assert!(has(&args, "--referer", "https://site.example/") && has(&args, "--user-agent", "Browser"));
        assert!(has(&args, "--add-headers", "Origin:https://site.example"));
        assert!(has(&args, "--extractor-args", "generic:fragment_query;variant_query"));
        let plain = Task { url: "https://cdn.example/a/master.m3u8", ..stream };
        assert!(!video_args(&plain, None).iter().any(|a| a == "--extractor-args"));
        let stream = Task { url: "https://cdn.example/a/master.M3U8?t=1", ..plain };
        // Another video of this name is not taken for the same; a part of this one is.
        std::fs::write(dir.join("100% real_ part 1.mp4.part"), b"").unwrap();
        assert!(has(&video_args(&stream, None), "--output", "100%% real_ part 1.%(ext)s"));
        std::fs::write(dir.join("100% real_ part 1.mp4"), b"").unwrap();
        assert!(has(&video_args(&stream, None), "--output", "100%% real_ part 1 (1).%(ext)s"));
        assert!(!is_stream("https://a.example/x.mp4?y=.m3u8") && !is_stream("/d/x.m3u8"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cookies_are_written_line_by_line() {
        let good = Cookie { domain: ".a.example".into(), path: "/".into(), name: "n".into(), value: "v".into(), ..Default::default() };
        let host = Cookie { host_only: true, secure: true, domain: "b.example".into(), ..good.clone() };
        let bad = Cookie { value: "x\nevil".into(), ..good.clone() };
        let text = cookie_file(&[good, host, bad]);
        let lines: Vec<&str> = text.lines().skip(1).collect();
        assert_eq!(lines, [".a.example\tTRUE\t/\tFALSE\t0\tn\tv", "b.example\tFALSE\t/\tTRUE\t0\tn\tv"]);
    }

    #[test]
    fn errors_are_taken_out_of_the_output() {
        assert_eq!(error_of("ERROR: [x] 1: gone; please report this issue on").as_deref(), Some("[x] 1: gone"));
        assert_eq!(error_of("[pixiv][error] login required").as_deref(), Some("login required"));
        assert_eq!(error_of("WARNING: old"), None);
    }
}
