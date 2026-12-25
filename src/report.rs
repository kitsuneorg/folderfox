//! "Report a problem": a zip with what is needed to look into a fault, made
//! only when asked for and sent by nobody but the user. It holds the version
//! and the system, a short log and the settings; names of files and folders,
//! addresses and logins are taken out first (`hide_names`, `hide_values`).

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(true);
static LINES: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
const MAX_LINES: usize = 400;
/// A crash file larger than this starts anew.
const MAX_CRASH_FILE: u64 = 128 * 1024;

/// The "keep a log" setting; off also forgets the lines kept so far.
pub fn set_enabled(on: bool) {
    ON.store(on, Ordering::Relaxed);
    if !on {
        LINES.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// Keeps a line in memory for a report. Nothing is written to disk.
pub fn note(line: impl Into<String>) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    let line = format!("{} {}", chrono::Local::now().format("%H:%M:%S"), line.into());
    let mut lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
    if lines.len() == MAX_LINES {
        lines.pop_front();
    }
    lines.push_back(line);
}

/// What an error says without whom it is about. Errors often start with a
/// bare file name ("name: cause"), which nothing tells from other words, so
/// only the program's own texts (unfilled) and system error numbers stay.
pub fn cause(error: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut rest = error;
    loop {
        if let Some(own) = own_text(rest) {
            out.push(own.into());
            break;
        }
        let (part, next) = rest.split_once(": ").map_or((rest, None), |(a, b)| (a, Some(b)));
        out.push(match (own_text(part), os_error(part)) {
            (Some(own), _) => own.into(),
            (None, Some(n)) => format!("os error {n}"),
            _ => "<…>".into(),
        });
        match next {
            Some(n) => rest = n,
            None => break,
        }
    }
    out.join(": ")
}

fn os_error(text: &str) -> Option<i32> {
    text.rsplit_once("(os error ")?.1.split(')').next()?.parse().ok()
}

/// The text of ours that `text` was made from.
fn own_text(text: &str) -> Option<&'static str> {
    // Templates that are nearly all values ("{}: {}") would fit anything.
    let telling = |t: &str| t.chars().filter(|c| c.is_alphabetic()).count() >= 6;
    crate::i18n::templates().filter(|t| telling(t) && fits(t, text)).max_by_key(|t| t.len())
}

fn fits(template: &str, text: &str) -> bool {
    let mut parts = template.split("{}");
    let Some(mut rest) = parts.next().and_then(|first| text.strip_prefix(first)) else { return false };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else { return rest.is_empty() };
    for part in middle {
        let Some(at) = rest.find(part) else { return false };
        rest = &rest[at + part.len()..];
    }
    rest.ends_with(last)
}

fn crash_file() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("FolderFox").join("crash.log"))
}

/// Writes every panic with the last log lines to the crash file, names
/// hidden, so a report made after a crash can say what happened.
pub fn install_hook() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        before(info);
        if !ON.load(Ordering::Relaxed) {
            return;
        }
        let what = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let at = info.location().map_or(String::new(), |l| format!("{}:{}", tail(l.file()), l.line()));
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        // `try_lock`: the panic may have happened while a line was added.
        let recent: Vec<String> =
            LINES.try_lock().map(|l| l.iter().rev().take(20).rev().cloned().collect()).unwrap_or_default();
        let text = format!(
            "--- {} FolderFox {}\npanic at {at} ({thread}): {}\n{}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            env!("CARGO_PKG_VERSION"),
            hide_names(&what),
            hide_names(&recent.join("\n")),
        );
        let Some(path) = crash_file() else { return };
        let _ = path.parent().map(std::fs::create_dir_all);
        let fresh = std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_CRASH_FILE);
        let file = std::fs::OpenOptions::new().create(true).write(true).append(!fresh).truncate(fresh).open(&path);
        if let Ok(mut f) = file {
            let _ = f.write_all(text.as_bytes());
        }
    }));
}

/// The last two parts of a source path: "src/pane.rs" without the rest.
fn tail(path: &str) -> String {
    let parts: Vec<&str> = path.split(['/', '\\']).collect();
    parts[parts.len().saturating_sub(2)..].join("/")
}

/// Takes paths, addresses and what is in quotes out of a log text; of a file
/// only the extension stays.
pub fn hide_names(text: &str) -> String {
    text.lines().map(|l| hide_logins(&hide_line(l))).collect::<Vec<_>>().join("\n")
}

/// "user@host" goes whole.
fn hide_logins(line: &str) -> String {
    let login = |w: &str| w.split_once('@').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty());
    line.split(' ').map(|w| if login(w) { "<…>" } else { w }).collect::<Vec<_>>().join(" ")
}

fn hide_line(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(close) = match c {
            '"' => Some('"'),
            '«' => Some('»'),
            '“' => Some('”'),
            // Rust quotes the text of a failed slice like this.
            '`' => Some('`'),
            '\'' if i == 0 || !chars[i - 1].is_alphanumeric() => Some('\''),
            _ => None,
        } {
            let escaped = |j: usize| c == '"' && chars[i + 1..j].iter().rev().take_while(|x| **x == '\\').count() % 2 == 1;
            let end = (i + 1..chars.len()).find(|&j| chars[j] == close && !escaped(j)).unwrap_or(chars.len());
            out.push(c);
            out.push_str(&stub(&chars[i + 1..end]));
            if end < chars.len() {
                out.push(close);
            }
            i = end + 1;
        } else if starts_path(&chars, i) {
            // Names may hold spaces, so everything up to a mark that ends a
            // path in our messages goes.
            let end = (i + 2..chars.len())
                .find(|&j| {
                    matches!(chars[j], '"' | '\'' | '«' | ',' | ';' | ')' | ']' | '>')
                        || (chars[j] == ':' && chars.get(j + 1).is_none_or(|n| *n == ' '))
                        || (chars[j] == ' ' && chars.get(j + 1) == Some(&'-') && chars.get(j + 2) == Some(&'>'))
                })
                .unwrap_or(chars.len());
            out.push_str(&stub(&chars[i..end]));
            i = end;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

/// A path or an address begins at `i`: `/x`, `~/x`, `C:\x`, `\\server`, `scheme://`.
fn starts_path(c: &[char], i: usize) -> bool {
    if i > 0 && (c[i - 1].is_alphanumeric() || matches!(c[i - 1], '/' | '.' | '_')) {
        return false;
    }
    let at = |k: usize| c.get(i + k).copied().unwrap_or(' ');
    let slash = |x: char| x == '/' || x == '\\';
    let name = |x: char| !x.is_whitespace() && !slash(x);
    if (slash(at(0)) && name(at(1))) || (at(0) == '~' && slash(at(1))) || (at(0) == '\\' && at(1) == '\\') {
        return true;
    }
    if at(0).is_ascii_alphabetic() && at(1) == ':' && slash(at(2)) {
        return true;
    }
    // A scheme of two letters or more.
    let n = c[i..].iter().take_while(|x| x.is_ascii_alphanumeric() || matches!(x, '+' | '-')).count();
    n > 1 && at(n) == ':' && at(n + 1) == '/' && at(n + 2) == '/'
}

fn stub(name: &[char]) -> String {
    let name: String = name.iter().collect();
    let ext = name.rsplit_once('.').map(|(_, e)| e).filter(|e| {
        (1..=5).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric())
    });
    ext.map_or_else(|| "<…>".into(), |e| format!("<….{e}>"))
}

/// Settings for the report: text that may name a file, a place or a person
/// is replaced; switches, numbers and short keys stay.
fn hide_values(v: &mut serde_json::Value) {
    use serde_json::Value;
    match v {
        Value::String(s) => {
            let plain = s.len() <= 40 && s.chars().all(|c| c.is_ascii_alphanumeric() || " -_+:#".contains(c));
            if !plain {
                *s = "<…>".into();
            }
        }
        Value::Array(a) => a.iter_mut().for_each(hide_values),
        Value::Object(o) => {
            // A custom toolbar button (`CustomButton`) can hold any command,
            // label and arguments; mask them even when they look harmless.
            if o.contains_key("command") {
                for field in ["command", "label"] {
                    if let Some(Value::String(s)) = o.get_mut(field)
                        && !s.is_empty()
                    {
                        *s = "<…>".into();
                    }
                }
                if let Some(Value::Array(args)) = o.get_mut("args") {
                    for arg in args {
                        if let Value::String(s) = arg
                            && !s.is_empty()
                        {
                            *s = "<…>".into();
                        }
                    }
                }
            }
            for (key, value) in o.iter_mut() {
                // Programs and addresses the user typed, even when short.
                let typed = ["terminal", "editor", "proxy", "mirror", "ffmpeg", "dir", "path", "user", "name", "host"];
                if value.is_string() && typed.iter().any(|t| key.contains(t)) && value != "" {
                    *value = Value::String("<…>".into());
                } else {
                    hide_values(value);
                }
            }
        }
        _ => {}
    }
}

fn system() -> String {
    let mut out = vec![
        format!("FolderFox {}", env!("CARGO_PKG_VERSION")),
        format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
    ];
    #[cfg(windows)]
    out.push(format!("Windows build {}", folderfox_win::win_extras::windows_build()));
    #[cfg(target_os = "linux")]
    {
        let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        let name = release.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).unwrap_or("?");
        out.push(name.trim_matches('"').to_string());
        let var = |k: &str| std::env::var(k).unwrap_or_default();
        out.push(format!("desktop: {} ({})", var("XDG_CURRENT_DESKTOP"), var("XDG_SESSION_TYPE")));
        out.push(format!("AppImage: {}", std::env::var_os("APPIMAGE").is_some()));
    }
    out.push(format!("portable: {}", crate::settings_file::portable() == crate::settings_file::Portable::On));
    let (stalls, worst) = crate::ui_stall::stats();
    out.push(format!("slow frames: {stalls}, worst {worst:.0} ms"));
    for tool in crate::about::detect() {
        out.push(format!("{}: {}", tool.name, if tool.found { "found" } else { "missing" }));
    }
    format!("{}\n{}", out.join("\n"), memory_section())
}

/// Parses the `VmRSS:` line of Linux `/proc/self/status`, returning kB.
fn parse_vm_rss_kb(text: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix("VmRSS:")?;
        rest.split_whitespace().next()?.parse().ok()
    })
}

fn rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        parse_vm_rss_kb(&status).map(|kb| kb.saturating_mul(1024))
    }
    #[cfg(windows)]
    {
        folderfox_win::memory::working_set_bytes()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        None
    }
}

/// Compact numeric memory breakdown (no file names or paths).
fn memory_section() -> String {
    let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
    let mut lines = vec!["[Memory]".to_string()];
    if let Some(rss) = rss_bytes() {
        lines.push(format!("RSS: {:.1} MiB", mib(rss)));
    }
    let (thumb_entries, thumb_bytes) = crate::preview::ThumbCache::memory_stats();
    lines.push(format!("ThumbCache: {thumb_entries} entries, {:.1} MiB", mib(thumb_bytes as u64)));
    let (shell, pack) = crate::icons::IconCache::memory_stats();
    lines.push(format!("IconCache: shell {shell}, pack {pack}"));
    lines.join("\n")
}

/// The files of a report: name in the zip and text.
fn parts() -> Vec<(String, String)> {
    let lines: Vec<String> = LINES.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect();
    let mut out = vec![("system.txt".to_string(), system()), ("log.txt".to_string(), hide_names(&lines.join("\n")))];
    if let Some(crash) = crash_file().and_then(|f| std::fs::read(f).ok()) {
        out.push(("crash.txt".into(), String::from_utf8_lossy(&crash).into_owned()));
    }
    let dir = crate::util::config_dir().unwrap_or_default();
    for name in ["general.json", "appearance.json", "preview.json", "keymap.json"] {
        let Ok(text) = std::fs::read_to_string(dir.join(name)) else { continue };
        let Ok(mut value) = serde_json::from_str(&text) else { continue };
        hide_values(&mut value);
        out.push((format!("settings/{name}"), serde_json::to_string_pretty(&value).unwrap_or_default()));
    }
    out
}

/// Writes the report into the downloads folder (or home) and returns its path.
pub fn make() -> Result<PathBuf, String> {
    let dir = dirs::download_dir().filter(|d| d.is_dir()).or_else(dirs::home_dir).ok_or("no folder to write to")?;
    let path = dir.join(format!("FolderFox-report-{}.zip", chrono::Local::now().format("%Y-%m-%d-%H%M%S")));
    write_zip(&path, &parts())?;
    Ok(path)
}

/// A zip of small texts, through `write_bytes_atomic`.
pub fn write_zip(path: &Path, parts: &[(String, String)]) -> Result<(), String> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, text) in parts {
        zip.start_file(name.as_str(), options).map_err(|e| e.to_string())?;
        zip.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    }
    let bytes = zip.finish().map_err(|e| e.to_string())?.into_inner();
    crate::util::write_bytes_atomic(path, &bytes, false).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::{hide_names, hide_values, tail};
    use core::prelude::v1::test;

    #[test]
    fn names_leave_the_log() {
        for (from, to) in [
            ("Copy [\"/home/ann/My tax 2026.pdf\"] -> Some(\"/mnt/b\")", "Copy [\"<….pdf>\"] -> Some(\"<…>\")"),
            ("cannot open /home/ann/a b/c.txt: no such file", "cannot open <….txt>: no such file"),
            (r"cannot open C:\Users\Ann\x.docx: denied", "cannot open <….docx>: denied"),
            (r"share \\nas\ann\films", "share <…>"),
            ("mount sftp://ann@nas.lan:22/data, retry", "mount <…>, retry"),
            ("«Отчёт Анны.xlsx» занят", "«<….xlsx>» занят"),
            ("moved ~/secret plan -> /tmp/x.y", "moved <…> -> <….y>"),
            (r#"drop ["C:\\"] -> "D:\\", "secret""#, r#"drop ["<…>"] -> "<…>", "<…>""#),
            ("byte index 3 is inside 'é' of `Anna.txt`", "byte index 3 is inside '<…>' of `<….txt>`"),
            ("took 3/4 of 120 ms, 50%", "took 3/4 of 120 ms, 50%"),
        ] {
            assert_eq!(hide_names(from), to);
        }
    }

    #[test]
    fn errors_lose_bare_names() {
        use super::cause;
        assert_eq!(cause("Anna.txt: Permission denied (os error 13)"), "<…>: os error 13");
        assert_eq!(cause("Anna: secret plan"), "<…>: <…>");
        assert_eq!(cause("«Anna.txt» уже существует"), "«{}» уже существует");
        assert!(!cause("Не найдено: Anna").contains("Anna"));
        assert!(!cause("Anna: «Boris» уже существует").contains("ris"));
    }

    #[test]
    fn settings_keep_switches_and_lose_texts() {
        let mut v = serde_json::json!({
            "language": "ru", "show_hidden": true, "terminal": "kitty", "update_mirror": "",
            "icon_pack": "theme:Papirus-Dark", "convert": {"ffmpeg": "/opt/ann/ffmpeg"}, "keys": ["ctrl-c"],
            "note": "Папка Анны"
        });
        hide_values(&mut v);
        assert_eq!(
            v,
            serde_json::json!({
                "language": "ru", "show_hidden": true, "terminal": "<…>", "update_mirror": "",
                "icon_pack": "theme:Papirus-Dark", "convert": {"ffmpeg": "<…>"}, "keys": ["ctrl-c"],
                "note": "<…>"
            })
        );
    }

    #[test]
    fn parses_vm_rss_from_proc_status() {
        assert_eq!(super::parse_vm_rss_kb("Name:\tfolderfox\nVmRSS:\t  123456 kB\nThreads: 8\n"), Some(123456));
        assert_eq!(super::parse_vm_rss_kb("VmRSS: 42 kB"), Some(42));
        assert_eq!(super::parse_vm_rss_kb("VmHWM: 99 kB\n"), None);
        assert_eq!(super::parse_vm_rss_kb("VmRSS:\n"), None);
        assert_eq!(super::parse_vm_rss_kb(""), None);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn memory_section_is_numeric_only() {
        let text = super::memory_section();
        assert!(text.starts_with("[Memory]\nRSS: ") && text.contains("ThumbCache: ") && text.contains("IconCache: shell "));
        assert!(!text.contains('/'));
    }

    #[test]
    fn source_paths_are_cut() {
        assert_eq!(tail("/home/ann/build/src/pane.rs"), "src/pane.rs");
        assert_eq!(tail("main.rs"), "main.rs");
    }

    #[test]
    fn custom_toolbar_buttons_lose_command_label_and_args() {
        let mut v = serde_json::json!({
            "ui": {
                "toolbar": {
                    "items": [
                        "AddressBar",
                        {"Custom": {
                            "id": "c1", "label": "sync", "icon": "terminal",
                            "command": "rclone", "args": ["sync", "/home/ann", "remote:/backup"]
                        }}
                    ],
                    "compact": false
                }
            },
            "toolbar_buttons": [
                {"id": "c2", "label": "tool", "command": "sh", "args": ["-c", "echo secret"]}
            ]
        });
        hide_values(&mut v);
        let custom = &v["ui"]["toolbar"]["items"][1]["Custom"];
        assert_eq!(custom["label"], "<…>");
        assert_eq!(custom["command"], "<…>");
        assert_eq!(custom["args"], serde_json::json!(["<…>", "<…>", "<…>"]));
        let direct = &v["toolbar_buttons"][0];
        assert_eq!(direct["label"], "<…>");
        assert_eq!(direct["command"], "<…>");
        assert_eq!(direct["args"], serde_json::json!(["<…>", "<…>"]));
    }
}
