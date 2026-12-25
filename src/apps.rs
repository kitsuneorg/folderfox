//! "Open with" on Linux: MIME lookup and freedesktop desktop entries.
//!
//! Everything here is plain std (no UI). Parsing and Exec expansion are pure
//! functions so they can be tested; scanning and launching touch the system.

#![cfg_attr(windows, allow(dead_code))]

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// One application from a `.desktop` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopApp {
    /// Desktop file id, e.g. `org.gnome.gedit.desktop`.
    pub id: String,
    pub name: String,
    pub exec: String,
    pub mime: Vec<String>,
    pub terminal: bool,
    pub path: PathBuf,
    /// Icon name or file (Windows: the file that holds the icon).
    pub icon: String,
}

/// Fields of `[Desktop Entry]` we care about; `None` when the entry must not
/// be listed (hidden, not an application, no Exec, failed TryExec).
pub fn parse_desktop(text: &str, lang: &str) -> Option<DesktopApp> {
    let mut in_entry = false;
    let (mut name, mut name_loc, mut exec, mut mime) = (None, None, None, Vec::new());
    let (mut hidden, mut terminal, mut try_exec, mut kind) = (false, false, None, None);
    let mut icon = String::new();
    let lang_key = format!("Name[{lang}]");
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "Name" => name = Some(unescape(v)),
            "Exec" => exec = Some(unescape(v)),
            "MimeType" => mime = v.split(';').filter(|s| !s.is_empty()).map(str::to_string).collect(),
            "NoDisplay" | "Hidden" => hidden |= v == "true",
            "Terminal" => terminal = v == "true",
            "Icon" => icon = unescape(v),
            "TryExec" => try_exec = Some(v.to_string()),
            "Type" => kind = Some(v.to_string()),
            _ if !lang.is_empty() && k == lang_key => name_loc = Some(unescape(v)),
            _ => {}
        }
    }
    if hidden || kind.as_deref().is_some_and(|k| k != "Application") {
        return None;
    }
    if let Some(t) = try_exec.filter(|t| !t.is_empty())
        && !in_path(&t)
    {
        return None;
    }
    Some(DesktopApp {
        id: String::new(),
        name: name_loc.or(name)?,
        exec: exec?,
        mime,
        terminal,
        path: PathBuf::new(),
        icon,
    })
}

/// Desktop-entry string escapes (\s \n \t \r \\).
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn in_path(cmd: &str) -> bool {
    if cmd.contains('/') {
        return crate::util::is_executable(Path::new(cmd));
    }
    crate::util::find_executable(cmd).is_some()
}

/// Associations from a `mimeapps.list`.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct MimeApps {
    pub default: HashMap<String, Vec<String>>,
    pub added: HashMap<String, Vec<String>>,
    pub removed: HashMap<String, Vec<String>>,
}

pub fn parse_mimeapps(text: &str, into: &mut MimeApps) {
    let mut section = 0u8;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            section = match line {
                "[Default Applications]" => 1,
                "[Added Associations]" => 2,
                "[Removed Associations]" => 3,
                _ => 0,
            };
            continue;
        }
        if section == 0 || line.starts_with('#') {
            continue;
        }
        let Some((mime, apps)) = line.split_once('=') else { continue };
        let apps: Vec<String> = apps.split(';').filter(|s| !s.is_empty()).map(str::to_string).collect();
        let map = match section {
            1 => &mut into.default,
            2 => &mut into.added,
            _ => &mut into.removed,
        };
        // Earlier files win: append, never replace, and keep order.
        let list = map.entry(mime.trim().to_string()).or_default();
        for a in apps {
            if !list.contains(&a) {
                list.push(a);
            }
        }
    }
}

/// Splits an Exec value into arguments (Desktop Entry spec quoting: double
/// or single quotes group, a backslash inside double quotes escapes `"`, backtick, `$`, `\`).
pub fn split_exec(exec: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut quote: Option<char> = None;
    let mut it = exec.chars();
    while let Some(c) = it.next() {
        match c {
            '"' | '\'' if quote == Some(c) => {
                quote = None;
                has = true;
            }
            '"' | '\'' if quote.is_none() => {
                quote = Some(c);
                has = true;
            }
            '\\' if quote == Some('"') => match it.next() {
                Some(n) => cur.push(n),
                None => cur.push('\\'),
            },
            c if c.is_whitespace() && quote.is_none() => {
                if has {
                    args.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        args.push(cur);
    }
    args
}

fn file_uri(p: &Path) -> String {
    crate::util::file_uri(p)
}

/// Expands field codes. Returns one argv per launch: `%f`/`%u` apps start once
/// per file, `%F`/`%U` (or no field codes) once with all files.
pub fn expand_exec(app: &DesktopApp, files: &[PathBuf]) -> Vec<Vec<OsString>> {
    let args = split_exec(&app.exec);
    // The program itself must not come from a field code (e.g. `Exec=%f`).
    if args.first().is_none_or(|a| a.starts_with('%')) {
        return Vec::new();
    }
    let single = args.iter().any(|a| a.contains("%f") || a.contains("%u"));
    let has_any_code = args.iter().any(|a| a.contains('%'));
    let batches: Vec<&[PathBuf]> = if single && files.len() > 1 {
        files.chunks(1).collect()
    } else {
        vec![files]
    };
    batches
        .into_iter()
        .map(|batch| {
            let mut argv = expand_args(&args, app, batch);
            if !has_any_code && !batch.is_empty() {
                argv.extend(batch.iter().map(|f| f.as_os_str().to_owned()));
            }
            argv
        })
        .collect()
}

fn expand_args(args: &[String], app: &DesktopApp, files: &[PathBuf]) -> Vec<OsString> {
    let mut out: Vec<OsString> = Vec::new();
    for a in args {
        match a.as_str() {
            "%F" => out.extend(files.iter().map(|f| f.as_os_str().to_owned())),
            "%U" => out.extend(files.iter().map(|f| OsString::from(file_uri(f)))),
            _ => {
                let mut s = OsString::new();
                let mut it = a.chars();
                while let Some(c) = it.next() {
                    if c != '%' {
                        s.push(c.encode_utf8(&mut [0; 4]));
                        continue;
                    }
                    match it.next() {
                        Some('f') => s.push(files.first().map(|f| f.as_os_str()).unwrap_or_default()),
                        Some('u') => s.push(files.first().map(|f| file_uri(f)).unwrap_or_default()),
                        Some('F') => {
                            for (i, f) in files.iter().enumerate() {
                                if i > 0 {
                                    s.push(" ");
                                }
                                s.push(f.as_os_str());
                            }
                        }
                        Some('U') => s.push(files.iter().map(|f| file_uri(f)).collect::<Vec<_>>().join(" ")),
                        Some('c') => s.push(&app.name),
                        Some('k') => s.push(app.path.as_os_str()),
                        Some('%') => s.push("%"),
                        // %i, %d, %D, %n, %N, %v, %m and unknown codes: dropped.
                        Some(_) | None => {}
                    }
                }
                // An argument that was only a dropped code disappears.
                if !(s.is_empty() && a.starts_with('%')) {
                    out.push(s);
                }
            }
        }
    }
    out
}

// ---- MIME -----------------------------------------------------------------

pub(crate) fn ext_mime(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "txt" | "log" | "md" | "ini" | "cfg" | "conf" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        "xml" => "application/xml",
        "json" => "application/json",
        "js" => "text/javascript",
        "rs" => "text/rust",
        "py" => "text/x-python",
        "c" => "text/x-csrc",
        "h" => "text/x-chdr",
        "cpp" | "cc" => "text/x-c++src",
        "java" => "text/x-java",
        "sh" => "application/x-shellscript",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "tif" | "tiff" => "image/tiff",
        "avif" => "image/avif",
        "jxl" => "image/jxl",
        "jp2" => "image/jp2",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/x-wav",
        "m4a" => "audio/mp4",
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        "tar" => "application/x-tar",
        "gz" => "application/gzip",
        "xz" => "application/x-xz",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "odt" => "application/vnd.oasis.opendocument.text",
        "epub" => "application/epub+zip",
        _ => return None,
    })
}

/// MIME type of a file: `xdg-mime` (2 s limit), else by extension. Results are
/// cached per path and mtime (content sniffing differs between files).
pub fn mime_of(path: &Path) -> String {
    if path.is_dir() {
        return "inode/directory".into();
    }
    static CACHE: Mutex<Vec<(PathBuf, Option<std::time::SystemTime>, String)>> = Mutex::new(Vec::new());
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if let Ok(c) = CACHE.lock()
        && let Some((_, _, m)) = c.iter().find(|(p, t, _)| p == path && *t == mtime)
    {
        return m.clone();
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let mime = xdg_mime(path)
        .or_else(|| ext_mime(&ext).map(str::to_string))
        .unwrap_or_else(|| "application/octet-stream".into());
    if let Ok(mut c) = CACHE.lock() {
        if c.len() >= 64 {
            c.clear();
        }
        c.push((path.to_path_buf(), mtime, mime.clone()));
    }
    mime
}

fn xdg_mime(path: &Path) -> Option<String> {
    use std::process::{Command, Stdio};
    // An absolute path never looks like an option.
    let abs = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().ok()?.join(path) };
    let mut child = Command::new("xdg-mime")
        .args(["query", "filetype"])
        .arg(abs)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(st)) if st.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    let m = out.trim().to_string();
    (m.contains('/')).then_some(m)
}

// ---- scanning -------------------------------------------------------------

struct Db {
    apps: Vec<DesktopApp>,
    assoc: MimeApps,
    at: Instant,
}

static DB: Mutex<Option<std::sync::Arc<Db>>> = Mutex::new(None);

fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut dirs = Vec::new();
    match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(d) => dirs.push(PathBuf::from(d)),
        None => dirs.extend(home.as_ref().map(|h| h.join(".local/share"))),
    }
    match std::env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty()) {
        Some(v) => dirs.extend(v.split(':').filter(|s| !s.is_empty()).map(PathBuf::from)),
        None => dirs.extend(["/usr/local/share", "/usr/share"].map(PathBuf::from)),
    }
    dirs.extend(home.map(|h| h.join(".local/share/flatpak/exports/share")));
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share"));
    let mut seen = Vec::new();
    dirs.retain(|d| {
        let dup = seen.contains(d);
        seen.push(d.clone());
        !dup
    });
    dirs
}

/// Programs are named in the language of the interface.
fn lang() -> String {
    match crate::i18n::language() {
        0 => return "ru".into(),
        1 => return String::new(),
        2 => return "de".into(),
        3 => return "zh_CN".into(),
        _ => {}
    }
    let l = std::env::var("LC_MESSAGES").or_else(|_| std::env::var("LANG")).unwrap_or_default();
    if l.starts_with("ru") {
        "ru".into()
    } else if l.starts_with("de") {
        "de".into()
    } else if l.starts_with("zh") {
        "zh_CN".into()
    } else {
        String::new()
    }
}

fn scan() -> Db {
    let lang = lang();
    let dirs = data_dirs();
    let mut apps: Vec<DesktopApp> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for dir in &dirs {
        scan_dir(&dir.join("applications"), "", 0, &lang, &mut seen_ids, &mut apps);
    }
    let mut assoc = MimeApps::default();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let cfg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".config")));
    let mut files: Vec<PathBuf> = Vec::new();
    files.extend(cfg.map(|c| c.join("mimeapps.list")));
    for d in &dirs {
        files.push(d.join("applications/mimeapps.list"));
    }
    for f in files {
        if let Ok(text) = std::fs::read_to_string(&f) {
            parse_mimeapps(&text, &mut assoc);
        }
    }
    Db { apps, assoc, at: Instant::now() }
}

fn scan_dir(
    dir: &Path,
    prefix: &str,
    depth: usize,
    lang: &str,
    seen_ids: &mut std::collections::HashSet<String>,
    out: &mut Vec<DesktopApp>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten().take(5000) {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        // Do not follow directory symlinks; file symlinks (flatpak exports) are fine.
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            if depth < 6 {
                scan_dir(&path, &format!("{prefix}{name}-"), depth + 1, lang, seen_ids, out);
            }
            continue;
        }
        if !name.ends_with(".desktop") {
            continue;
        }
        let id = format!("{prefix}{name}");
        // Earlier data dirs shadow later ones.
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        if !std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 1 << 20) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        if let Some(mut app) = parse_desktop(&text, lang) {
            app.id = id;
            app.path = path;
            out.push(app);
        }
    }
}

fn db() -> std::sync::Arc<Db> {
    let Ok(mut g) = DB.lock() else { return std::sync::Arc::new(scan()) };
    if let Some(d) = g.as_ref()
        && d.at.elapsed() < Duration::from_secs(30)
    {
        return d.clone();
    }
    let d = std::sync::Arc::new(scan());
    *g = Some(d.clone());
    d
}

/// Parent MIME types worth trying (`text/x-python` -> `text/plain`).
fn parents(mime: &str) -> Vec<String> {
    let mut v = Vec::new();
    if mime.starts_with("text/") && mime != "text/plain" {
        v.push("text/plain".to_string());
    }
    if mime.ends_with("+xml") {
        v.push("application/xml".to_string());
    } else if mime.ends_with("+json") {
        v.push("application/json".to_string());
    }
    v
}

fn ranked(db: &Db, mime: &str) -> Vec<DesktopApp> {
    let mut order: Vec<String> = Vec::new();
    let removed = db.assoc.removed.get(mime);
    let push = |id: &String, order: &mut Vec<String>| {
        if !order.contains(id) && !removed.is_some_and(|r| r.contains(id)) {
            order.push(id.clone());
        }
    };
    for id in db.assoc.default.get(mime).into_iter().flatten() {
        push(id, &mut order);
    }
    for id in db.assoc.added.get(mime).into_iter().flatten() {
        push(id, &mut order);
    }
    for a in db.apps.iter().filter(|a| a.mime.iter().any(|m| m == mime)) {
        push(&a.id, &mut order);
    }
    for p in parents(mime) {
        for id in db.assoc.default.get(&p).into_iter().flatten().chain(db.assoc.added.get(&p).into_iter().flatten()) {
            push(id, &mut order);
        }
        for a in db.apps.iter().filter(|a| a.mime.contains(&p)) {
            push(&a.id, &mut order);
        }
    }
    order.iter().filter_map(|id| db.apps.iter().find(|a| &a.id == id).cloned()).collect()
}

/// Applications that can open `path`, best first. May run `xdg-mime`; call
/// from a background thread.
pub fn apps_for(path: &Path) -> Vec<DesktopApp> {
    #[cfg(windows)]
    return registered(&extension(path));
    #[cfg(not(windows))]
    apps_for_mime(&mime_of(path))
}

/// Gets what the menu of `path` needs before it is asked for, so that the
/// menu opens at once. Off the UI thread.
pub fn warm(path: &Path) {
    for app in apps_for(path) {
        app_icon(&app);
    }
}

/// Whether `id` is a plain desktop file id that can be passed to `xdg-mime`
/// as an argument: ends with `.desktop`, no path separators or NUL, never an
/// option.
#[cfg(target_os = "linux")]
fn valid_desktop_id(id: &str) -> bool {
    id.len() > ".desktop".len()
        && id.ends_with(".desktop")
        && !id.starts_with('-')
        && !id.contains(['/', '\\', '\0'])
}

/// Generic or executable types that must never become a system default:
/// choosing an app for them would change how the system opens unknown data,
/// scripts, binaries, desktop entries or directories.
#[cfg(target_os = "linux")]
const UNSAFE_DEFAULT_MIMES: &[&str] = &[
    "application/octet-stream",
    "inode/directory",
    "application/x-executable",
    "application/x-shellscript",
    "application/x-desktop",
    "application/x-sharedlib",
    "text/x-shellscript",
    "application/x-pie-executable",
    "application/x-ms-dos-executable",
    "application/x-msdownload",
    "application/vnd.microsoft.portable-executable",
    "application/vnd.appimage",
    "application/x-appimage",
    "text/x-python",
    "application/x-perl",
];

#[cfg(target_os = "linux")]
fn default_mime_allowed(mime: &str) -> bool {
    if mime.is_empty() || mime.starts_with('-') || mime.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let base = mime.split(';').next().unwrap_or("");
    let Some((kind, subtype)) = base.split_once('/') else { return false };
    if kind.is_empty() || subtype.is_empty() || subtype.contains('/') || kind.eq_ignore_ascii_case("inode") {
        return false;
    }
    !UNSAFE_DEFAULT_MIMES.iter().any(|bad| base.eq_ignore_ascii_case(bad))
}

/// Makes the installed desktop application `desktop_id` the default for files
/// of the same MIME type as `path`. Linux only: runs `xdg-mime default`
/// directly (no shell). Blocks; call off the UI thread.
#[cfg(target_os = "linux")]
pub fn set_default_app(path: &Path, desktop_id: &str) -> Result<(), String> {
    if !valid_desktop_id(desktop_id) {
        return Err("invalid desktop file id".into());
    }
    let mime = mime_of(path);
    if !default_mime_allowed(&mime) {
        return Err(format!("unsafe MIME type for default app: {mime}"));
    }
    // Only an application that is installed and listed may be made the
    // default, never an arbitrary id written into mimeapps.list.
    if !db().apps.iter().any(|a| a.id == desktop_id) {
        return Err(format!("unknown application: {desktop_id}"));
    }
    use std::process::{Command, Stdio};
    let out = Command::new("xdg-mime")
        .args(["default", desktop_id, &mime])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("xdg-mime: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("xdg-mime default failed: {}", out.status)
        } else {
            format!("xdg-mime default failed: {}", detail)
        });
    }
    // The cached mimeapps.list is stale now: rebuild it on the next lookup.
    let mut g = DB.lock().unwrap_or_else(|e| e.into_inner());
    *g = None;
    Ok(())
}

/// Programs registered for `ext`. Kept for a minute: asking Windows takes
/// longer than a menu should.
#[cfg(windows)]
fn registered(ext: &str) -> Vec<DesktopApp> {
    type Known = std::collections::HashMap<String, (std::time::Instant, Vec<DesktopApp>)>;
    static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
    let ext = ext.to_lowercase();
    let lock = || KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, apps)) = lock().get_or_insert_default().get(&ext)
        && at.elapsed() < std::time::Duration::from_secs(60)
    {
        return apps.clone();
    }
    let apps: Vec<DesktopApp> = folderfox_win::assoc::list(&ext)
        .into_iter()
        .map(|h| DesktopApp {
            id: h.name,
            name: h.label,
            exec: String::new(),
            mime: Vec::new(),
            terminal: false,
            path: PathBuf::new(),
            icon: h.icon.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        })
        .collect();
    lock().get_or_insert_default().insert(ext, (std::time::Instant::now(), apps.clone()));
    apps
}

#[cfg(windows)]
fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Every installed application by name, for "Another application" (Linux;
/// Windows has its own dialog).
pub fn all_apps() -> Vec<DesktopApp> {
    if cfg!(windows) {
        return Vec::new();
    }
    let mut apps = db().apps.clone();
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps.dedup_by(|a, b| a.name == b.name && a.exec == b.exec);
    apps
}

/// The icon of `app`, about 16 px wide (drawn at twice that). Blocks; kept
/// for the next menu.
pub fn app_icon(app: &DesktopApp) -> Option<std::sync::Arc<gpui_kit::RenderImage>> {
    type Icons = std::collections::HashMap<String, Option<std::sync::Arc<gpui_kit::RenderImage>>>;
    static ICONS: std::sync::Mutex<Option<Icons>> = std::sync::Mutex::new(None);
    if app.icon.is_empty() {
        return None;
    }
    let lock = || ICONS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(known) = lock().get_or_insert_default().get(&app.icon) {
        return known.clone();
    }
    let icon = crate::icon_theme::app_icon(&app.icon);
    lock().get_or_insert_default().insert(app.icon.clone(), icon.clone());
    icon
}

pub fn apps_for_mime(mime: &str) -> Vec<DesktopApp> {
    ranked(&db(), mime)
}

/// Starts `app` with `files`. Terminal apps run inside `$TERMINAL -e`.
pub fn launch(app: &DesktopApp, files: &[PathBuf]) -> Result<(), String> {
    #[cfg(windows)]
    if app.exec.is_empty() {
        let ext = files.first().map(|f| extension(f)).unwrap_or_default();
        return folderfox_win::assoc::open(&ext, &app.id, files);
    }
    use std::process::{Command, Stdio};
    let cwd = files.first().and_then(|f| f.parent()).map(Path::to_path_buf);
    let argvs = expand_exec(app, files);
    if argvs.is_empty() {
        return Err("empty Exec".into());
    }
    for argv in argvs {
        let mut argv = argv;
        if app.terminal {
            let term = terminal_prefix().ok_or_else(|| "no terminal".to_string())?;
            let mut full: Vec<OsString> = term.into_iter().map(OsString::from).collect();
            full.extend(argv);
            argv = full;
        }
        // Resolve the program before changing directory: a planted binary in
        // the folder being browsed must never be picked up.
        let prog = resolve_program(&argv[0]).ok_or_else(|| format!("{}: not found", argv[0].to_string_lossy()))?;
        let mut cmd = Command::new(prog);
        cmd.args(&argv[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if let Some(dir) = cwd.as_ref().filter(|d| d.is_dir()) {
            cmd.current_dir(dir);
        }
        let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", argv[0].to_string_lossy()))?;
        // Reap in the background so no zombie stays behind.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
    Ok(())
}

/// Absolute path of `prog`: a path with a separator is made absolute against
/// the current directory, a bare name is searched in absolute PATH entries
/// (empty and relative entries such as `.` are ignored).
fn resolve_program(prog: &OsStr) -> Option<PathBuf> {
    if prog.is_empty() {
        return None;
    }
    let p = Path::new(prog);
    if p.components().count() > 1 || prog.to_string_lossy().contains('/') {
        let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().ok()?.join(p) };
        return crate::util::is_executable(&abs).then_some(abs);
    }
    let name = prog.to_str()?;
    crate::util::find_executable(name)
}

fn terminal_prefix() -> Option<Vec<String>> {
    if let Some(t) = std::env::var("TERMINAL").ok().filter(|t| !t.trim().is_empty()) {
        let mut v = split_exec(&t);
        v.push("-e".into());
        return Some(v);
    }
    for (bin, flag) in [("kitty", "-e"), ("foot", "-e"), ("alacritty", "-e"), ("wezterm", "start"), ("konsole", "-e"), ("gnome-terminal", "--"), ("xterm", "-e")] {
        if in_path(bin) {
            return Some(vec![bin.to_string(), flag.to_string()]);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(exec: &str) -> DesktopApp {
        DesktopApp {
            icon: String::new(),
            id: "x.desktop".into(),
            name: "X".into(),
            exec: exec.into(),
            mime: vec![],
            terminal: false,
            path: PathBuf::from("/usr/share/applications/x.desktop"),
        }
    }

    #[test]
    fn split_quotes() {
        assert_eq!(split_exec(r#"env "A B" --x="c d" %f"#), vec!["env", "A B", "--x=c d", "%f"]);
        assert_eq!(split_exec(r#""a\"b" c"#), vec![r#"a"b"#, "c"]);
        assert_eq!(split_exec(r#"x "" y"#), vec!["x", "", "y"]);
    }

    #[test]
    fn expand_codes() {
        let f = vec![PathBuf::from("/tmp/a b.txt"), PathBuf::from("/tmp/c.txt")];
        // %F: one launch with all files.
        let r = expand_exec(&app("ed %F"), &f);
        assert_eq!(r, vec![vec!["ed", "/tmp/a b.txt", "/tmp/c.txt"]]);
        // %f: one launch per file.
        let r = expand_exec(&app("ed --open=%f %i"), &f);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0], vec!["ed", "--open=/tmp/a b.txt"]);
        // %U gives escaped URIs; %% is a literal percent.
        let r = expand_exec(&app("v %U 100%%"), &f[..1]);
        assert_eq!(r, vec![vec!["v", "file:///tmp/a%20b.txt", "100%"]]);
        // Dropped codes leave no empty argument.
        let r = expand_exec(&app("v %i %c %k"), &f[..1]);
        assert_eq!(r, vec![vec!["v", "X", "/usr/share/applications/x.desktop"]]);
    }

    #[test]
    fn desktop_file() {
        let text = "[Desktop Entry]\nType=Application\nName=Editor\nName[ru]=Редактор\nExec=ed %F\nMimeType=text/plain;text/x-c;\nTerminal=true\n[Desktop Action new]\nName=New\nExec=ed --new\n";
        let a = parse_desktop(text, "").unwrap();
        assert_eq!(a.name, "Editor");
        assert_eq!(a.exec, "ed %F");
        assert_eq!(a.mime, vec!["text/plain", "text/x-c"]);
        assert!(a.terminal);
        assert_eq!(parse_desktop(text, "ru").unwrap().name, "Редактор");
        assert!(parse_desktop("[Desktop Entry]\nName=A\nExec=a\nNoDisplay=true\n", "").is_none());
        assert!(parse_desktop("[Desktop Entry]\nName=A\nExec=a\nTryExec=/no/such/bin\n", "").is_none());
        assert!(parse_desktop("[Desktop Entry]\nType=Link\nName=A\nExec=a\n", "").is_none());
    }

    #[test]
    fn mimeapps_order_and_ranking() {
        let mut m = MimeApps::default();
        parse_mimeapps("[Default Applications]\ntext/plain=a.desktop;b.desktop;\n[Added Associations]\ntext/plain=c.desktop;\n[Removed Associations]\ntext/plain=d.desktop;\n", &mut m);
        parse_mimeapps("[Default Applications]\ntext/plain=z.desktop;\n", &mut m);
        assert_eq!(m.default["text/plain"], vec!["a.desktop", "b.desktop", "z.desktop"]);
        let mk = |id: &str, mime: &str| DesktopApp { id: id.into(), mime: vec![mime.into()], ..app("x") };
        let db = Db {
            apps: vec![mk("d.desktop", "text/plain"), mk("e.desktop", "text/plain"), mk("c.desktop", "x/y"), mk("a.desktop", "x/y"), mk("p.desktop", "text/plain")],
            assoc: m,
            at: Instant::now(),
        };
        let ids: Vec<String> = ranked(&db, "text/x-foo").into_iter().map(|a| a.id).collect();
        // Parent text/plain: default (a), added (c), then matching entries; d removed only for exact mime.
        assert_eq!(ids[0], "a.desktop");
        let ids: Vec<String> = ranked(&db, "text/plain").into_iter().map(|a| a.id).collect();
        assert_eq!(ids, vec!["a.desktop", "c.desktop", "e.desktop", "p.desktop"]);
    }

    #[test]
    fn field_code_program_rejected() {
        let f = vec![PathBuf::from("/tmp/a")];
        assert!(expand_exec(&app("%f"), &f).is_empty());
        assert!(expand_exec(&app("%U --x"), &f).is_empty());
        assert!(expand_exec(&app(""), &f).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_are_kept() {
        use std::os::unix::ffi::OsStringExt;
        let p = PathBuf::from(OsString::from_vec(b"/tmp/\xff.txt".to_vec()));
        let r = expand_exec(&app("ed %f %u"), std::slice::from_ref(&p));
        assert_eq!(r[0][1], p.as_os_str());
        assert_eq!(r[0][2], OsString::from("file:///tmp/%FF.txt"));
    }

    #[test]
    #[cfg(unix)]
    fn resolve_skips_relative_path_entries() {
        assert!(resolve_program(OsStr::new("")).is_none());
        assert!(resolve_program(OsStr::new("sh")).is_some_and(|p| p.is_absolute()));
    }

    #[test]
    fn ext_table() {
        assert_eq!(ext_mime("PNG"), Some("image/png"));
        assert_eq!(ext_mime("zzz"), None);
    }

    #[test]
    fn plus_json_fallback_and_exec_without_codes() {
        assert_eq!(parents("application/geo+json"), vec!["application/json"]);
        let f = vec![PathBuf::from("/tmp/a.json"), PathBuf::from("/tmp/b.json")];
        let r = expand_exec(&app("xed --flag"), &f);
        assert_eq!(r, vec![vec!["xed", "--flag", "/tmp/a.json", "/tmp/b.json"]]);
        assert_eq!(split_exec("ed 'a b' c"), vec!["ed", "a b", "c"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_id_validation() {
        assert!(valid_desktop_id("org.gnome.gedit.desktop"));
        assert!(valid_desktop_id("firefox.desktop"));
        for bad in [
            "",
            "gedit",
            "gedit.desktop.bak",
            ".desktop",
            "/usr/share/applications/gedit.desktop",
            "a/gedit.desktop",
            "a\\gedit.desktop",
            "a\0gedit.desktop",
            "-a.desktop",
            "--help",
            "--help.desktop",
        ] {
            assert!(!valid_desktop_id(bad), "{bad:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn default_mime_blacklist() {
        for bad in UNSAFE_DEFAULT_MIMES {
            assert!(!default_mime_allowed(bad), "{bad}");
            assert!(!default_mime_allowed(&format!("{bad};charset=utf-8")), "{bad}");
            assert!(!default_mime_allowed(&bad.to_ascii_uppercase()), "{bad}");
        }
        for good in ["text/plain", "image/png", "application/pdf", "video/mp4", "TEXT/PLAIN"] {
            assert!(default_mime_allowed(good), "{good}");
        }
        for bad in ["", "text/plain\n", " text/plain", "text/plain; charset=utf-8", "-text/plain", "octet-stream"] {
            assert!(!default_mime_allowed(bad), "{bad:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn set_default_app_rejects_bad_inputs_before_db_or_xdg_mime() {
        assert!(set_default_app(Path::new("/tmp/a.txt"), "../evil.desktop").is_err());
        assert!(set_default_app(Path::new("/tmp/a.txt"), "-evil.desktop").is_err());
        assert!(set_default_app(Path::new("/tmp/a.txt"), "evil").is_err());
        assert!(set_default_app(Path::new("/"), "gedit.desktop").is_err());
    }
}
