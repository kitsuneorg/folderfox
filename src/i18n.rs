//! Interface language. Russian strings in the code are the keys. English,
//! German and Simplified Chinese come from `i18n/en.tsv`, `i18n/de.tsv` and
//! `i18n/zh.tsv` (`russian<TAB>translation`, `#` comments), compiled in.
//! Other languages are user files `<config>/FolderFox/i18n/<code>.json`:
//! `{"name": "Deutsch", "strings": {"<russian>": "<translation>"}}`. A missing
//! key falls back to English, then to the Russian source.
//!
//! `tr("Открыть")` for plain text, `trf("Файлов: {}", &[&n])` for text with
//! values: `{}` takes the next value, `{0}`, `{1}`... a given one (so a
//! translation may reorder them). Values are formatted before the call.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Display;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{LazyLock, Mutex, RwLock};

/// Built-in languages: code, name in that language.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("ru", "Русский"),
    ("en", "English"),
    ("de", "Deutsch"),
    ("zh", "中文 (简体)"),
];

/// Largest language file read, and limits on its content.
const MAX_FILE: u64 = 4 << 20;
const MAX_STRINGS: usize = 50_000;
const MAX_STRING_LEN: usize = 8192;

/// 0 = Russian, 1 = English, 2 = German, 3 = Chinese, 4 = a user language in `USER`.
static MODE: AtomicU8 = AtomicU8::new(0);
const MODE_RU: u8 = 0;
const MODE_EN: u8 = 1;
const MODE_DE: u8 = 2;
const MODE_ZH: u8 = 3;
const MODE_USER: u8 = 4;

type Table = HashMap<String, &'static str>;

/// The loaded user language. Swapped as a whole on a language change; the
/// strings are leaked (a few per language switch, bounded by the file limits),
/// so `tr` can keep returning `&'static str`.
static USER: RwLock<Option<&'static Table>> = RwLock::new(None);

/// Leaked tables per language code with a hash of the file they came from, so
/// switching back to a language reuses its table instead of leaking another.
static LEAKED: Mutex<Option<HashMap<String, (u64, &'static Table)>>> = Mutex::new(None);

/// A user language preloaded off the UI thread for the next matching
/// `set_language` call, so activation does not read disk on the UI thread.
static PRELOADED: Mutex<Option<String>> = Mutex::new(None);

static EN: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| parse(include_str!("../i18n/en.tsv")));
static DE: LazyLock<HashMap<&'static str, &'static str>> =
    LazyLock::new(|| parse(include_str!("../i18n/de.tsv")));
static ZH: LazyLock<HashMap<&'static str, &'static str>> =
    LazyLock::new(|| parse(include_str!("../i18n/zh.tsv")));

fn parse(text: &'static str) -> HashMap<&'static str, &'static str> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .filter(|(ru, en)| !ru.is_empty() && !en.is_empty())
        .collect()
}

/// Every text of the program, Russian and English, `{}` unfilled.
pub fn templates() -> impl Iterator<Item = &'static str> {
    EN.iter()
        .flat_map(|(ru, en)| [*ru, *en])
        .chain(DE.values().copied())
        .chain(ZH.values().copied())
}

/// `<config>/FolderFox/i18n`.
pub fn dir() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("i18n"))
}

/// A language file: its display name and the translations.
#[derive(Debug, PartialEq)]
pub struct UserLang {
    pub name: String,
    pub strings: HashMap<String, String>,
}

/// Parses a language file; Err is a short reason for the settings page.
pub fn parse_lang(text: &str) -> Result<UserLang, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let name = v.get("name").and_then(|n| n.as_str()).map(str::trim).filter(|n| !n.is_empty());
    let name = name.ok_or("no \"name\"")?.chars().take(40).collect::<String>();
    let strings = v.get("strings").and_then(|s| s.as_object()).ok_or("no \"strings\" object")?;
    let strings = strings
        .iter()
        .filter_map(|(k, v)| Some((k, v.as_str()?)))
        .filter(|(k, v)| !k.is_empty() && !v.is_empty() && v.len() <= MAX_STRING_LEN)
        .take(MAX_STRINGS)
        .map(|(k, v)| (k.clone(), v.to_string()))
        .collect();
    Ok(UserLang { name, strings })
}

/// A code is the file stem: letters, digits, '-' and '_' only.
fn valid_code(code: &str) -> bool {
    !code.is_empty() && code.len() <= 32 && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The language file's text (regular files only, bounded read).
fn read_lang_text_in(root: &Path, code: &str) -> Result<String, String> {
    if !valid_code(code) {
        return Err("bad code".into());
    }
    let path = root.join(format!("{code}.json"));
    let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a file".into());
    }
    if meta.len() > MAX_FILE {
        return Err("file too large".into());
    }
    let mut text = String::new();
    let f = std::fs::File::open(&path).map_err(|e| e.to_string())?;
    f.take(MAX_FILE + 1).read_to_string(&mut text).map_err(|e| e.to_string())?;
    if text.len() as u64 > MAX_FILE {
        return Err("file too large".into());
    }
    Ok(text)
}

fn read_lang_text(code: &str) -> Result<String, String> {
    read_lang_text_in(&dir().ok_or("no config dir")?, code)
}

fn read_lang_in(root: &Path, code: &str) -> Result<UserLang, String> {
    parse_lang(&read_lang_text_in(root, code)?)
}

/// The user languages found: (code, name) of the valid files and a short
/// line for each invalid one. Built-in codes, `template` and dotfiles such as
/// `.catalog-manifest.json` are skipped.
pub fn user_languages() -> (Vec<(String, String)>, Vec<String>) {
    let Some(root) = dir() else { return (Vec::new(), Vec::new()) };
    user_languages_in(&root)
}

fn user_languages_in(root: &Path) -> (Vec<(String, String)>, Vec<String>) {
    let (mut found, mut errors) = (Vec::new(), Vec::new());
    let Ok(entries) = std::fs::read_dir(root) else { return (found, errors) };
    for e in entries.flatten().take(200) {
        let path = e.path();
        if path.file_name().and_then(|n| n.to_str()).is_none_or(|n| n.starts_with('.'))
            || path.extension().is_none_or(|x| x != "json")
        {
            continue;
        }
        let Some(code) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
        if code.starts_with('.') || code == "template" || LANGUAGES.iter().any(|(c, _)| *c == code) {
            continue;
        }
        match read_lang_in(root, &code) {
            Ok(l) => found.push((code, l.name)),
            Err(why) => errors.push(format!("{code}.json: {why}")),
        }
    }
    found.sort();
    (found, errors)
}

fn hash_of(text: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// The built-in language matching the system: Russian for a Russian system,
/// German for a German system, Chinese for a Chinese system, English otherwise.
/// Used as the default until the user picks one.
pub fn system_language() -> &'static str {
    #[cfg(windows)]
    {
        // SAFETY: no arguments, returns the user's UI language id.
        let lang = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
        match lang & 0x3ff {
            0x19 => "ru",
            0x07 => "de",
            0x04 => "zh",
            _ => "en",
        }
    }
    #[cfg(not(windows))]
    {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        // POSIX order: LANGUAGE (first entry), LC_ALL, LC_MESSAGES, LANG.
        let locale = var("LANGUAGE")
            .map(|v| v.split(':').next().unwrap_or("").to_string())
            .filter(|v| !v.is_empty())
            .or_else(|| var("LC_ALL"))
            .or_else(|| var("LC_MESSAGES"))
            .or_else(|| var("LANG"));
        lang_of_locale(locale.as_deref().unwrap_or(""))
    }
}

/// `ru_RU.UTF-8`, `ru`, `ru-RU` -> "ru"; `de_DE.UTF-8` -> "de";
/// `zh_CN.UTF-8` -> "zh"; anything else (incl. C/POSIX) -> "en".
#[cfg_attr(windows, allow(dead_code))]
fn lang_of_locale(locale: &str) -> &'static str {
    let code = locale.split(['_', '-', '.', '@']).next().unwrap_or("");
    if code.eq_ignore_ascii_case("ru") {
        "ru"
    } else if code.eq_ignore_ascii_case("de") {
        "de"
    } else if code.eq_ignore_ascii_case("zh") {
        "zh"
    } else {
        "en"
    }
}

#[cfg(test)]
mod system_language_tests {
    use super::lang_of_locale;

    #[test]
    fn locale_names_map_to_built_in_languages() {
        for ru in ["ru_RU.UTF-8", "ru", "ru-RU", "RU_ru", "ru_UA.UTF-8@euro"] {
            assert_eq!(lang_of_locale(ru), "ru", "{ru}");
        }
        for de in ["de_DE.UTF-8", "de", "de-AT", "DE_de", "de_CH.UTF-8"] {
            assert_eq!(lang_of_locale(de), "de", "{de}");
        }
        for zh in ["zh_CN.UTF-8", "zh", "zh-CN", "zh_TW.UTF-8", "ZH_hk"] {
            assert_eq!(lang_of_locale(zh), "zh", "{zh}");
        }
        for en in ["en_US.UTF-8", "C.UTF-8", "POSIX", "", "fr_FR.UTF-8", "rue_UA"] {
            assert_eq!(lang_of_locale(en), "en", "{en}");
        }
    }

    #[test]
    fn system_language_detects_german_and_chinese_locales() {
        assert_eq!(lang_of_locale("de_DE.UTF-8"), "de");
        assert_eq!(lang_of_locale("zh_CN.UTF-8"), "zh");
    }
}

/// Reads and parses a user language file off the UI thread and caches its
/// table so the next matching `set_language(code)` activates it without disk I/O.
pub fn preload_user_language(code: &str) {
    let loaded = load_user_from_disk(code).is_some();
    *PRELOADED.lock().unwrap_or_else(|e| e.into_inner()) =
        loaded.then(|| code.to_string());
}

fn load_user_from_disk(name: &str) -> Option<&'static Table> {
    let text = read_lang_text(name).ok()?;
    let h = hash_of(&text);
    let parsed = parse_lang(&text).ok()?;
    let mut cache = LEAKED.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some((old, table)) = cache.get(name)
        && *old == h
    {
        return Some(*table);
    }
    let table: Table =
        parsed.strings.into_iter().map(|(k, v)| (k, &*Box::leak(v.into_boxed_str()))).collect();
    let table: &'static Table = Box::leak(Box::new(table));
    cache.insert(name.to_string(), (h, table));
    Some(table)
}

/// Switches the language; an unknown or broken user language means Russian.
/// User-provided `<code >.json` files take precedence over built-in `de`/`zh`
/// so custom overrides stay active after an upgrade.
pub fn set_language(code: &str) {
    let preloaded = {
        let mut guard = PRELOADED.lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    let load_user = |name: &str| -> Option<u8> {
        let table = if preloaded.as_deref() == Some(name) {
            LEAKED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(|cache| cache.get(name))
                .map(|(_, table)| *table)
        } else {
            None
        };
        let table = match table {
            Some(table) => table,
            None => load_user_from_disk(name)?,
        };
        if let Ok(mut u) = USER.write() {
            *u = Some(table);
        }
        Some(MODE_USER)
    };
    let mode = match code {
        "ru" => MODE_RU,
        "en" => MODE_EN,
        "de" => load_user("de").unwrap_or(MODE_DE),
        "zh" => load_user("zh").unwrap_or(MODE_ZH),
        other => load_user(other).unwrap_or(MODE_RU),
    };
    MODE.store(mode, Ordering::Relaxed);
    // The ready-made components have their own words.
    gpui_kit::component::set_locale(match mode {
        MODE_RU => "ru",
        MODE_ZH => "zh-CN",
        _ => "en",
    });
    #[cfg(windows)]
    folderfox_win::tray::set_labels(tr("Открыть FolderFox"), tr("Выход"));
}

/// 0 Russian, 1 English, 2 German, 3 Chinese, 4 a user language.
pub fn language() -> u8 {
    MODE.load(Ordering::Relaxed)
}

/// `user` first, then English, then the Russian source.
fn resolve(user: Option<&Table>, ru: &'static str) -> &'static str {
    user.and_then(|t| t.get(ru).copied()).or_else(|| EN.get(ru).copied()).unwrap_or(ru)
}

/// A compiled-in table first, then English, then the Russian source.
fn resolve_builtin(
    table: &'static HashMap<&'static str, &'static str>,
    ru: &'static str,
) -> &'static str {
    table.get(ru).copied().or_else(|| EN.get(ru).copied()).unwrap_or(ru)
}

/// The text in the current language.
pub fn tr(ru: &'static str) -> &'static str {
    match MODE.load(Ordering::Relaxed) {
        MODE_EN => EN.get(ru).copied().unwrap_or(ru),
        MODE_DE => resolve_builtin(&DE, ru),
        MODE_ZH => resolve_builtin(&ZH, ru),
        MODE_USER => resolve(USER.read().ok().and_then(|u| *u), ru),
        _ => ru,
    }
}

/// Writes `i18n/template.json`: every known string, Russian => English, to
/// translate and save under another name. Returns the file.
pub fn export_template() -> Result<PathBuf, String> {
    let dir = dir().ok_or("no config dir")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let strings: BTreeMap<&str, &str> = EN.iter().map(|(k, v)| (*k, *v)).collect();
    let json = serde_json::json!({ "name": "My language", "strings": strings });
    let path = dir.join("template.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&json).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    Ok(path)
}

/// `tr` with values put into `{}` / `{N}`.
pub fn trf(ru: &'static str, args: &[&dyn Display]) -> String {
    fill(tr(ru), args)
}

/// A text of ours that is not in the code as a literal here (a label kept in
/// the settings, an error of a library crate) in the current language.
fn exact(text: &str) -> Option<&'static str> {
    let (ru, _) = EN.get_key_value(text)?;
    Some(tr(ru))
}

/// `text` translated when it is one of ours, else as it is.
pub fn label(text: &str) -> &str {
    exact(text).or_else(|| RU_OF.get(text).map(|ru| tr(ru))).unwrap_or(text)
}

/// " (copy)", " (copy 2)"... for a copy put next to the original.
pub fn copy_suffix(n: usize) -> String {
    if n == 1 { format!(" ({})", tr("копия")) } else { format!(" ({} {n})", tr("копия")) }
}

/// English text => its Russian key; the first line of the file wins.
static RU_OF: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    let mut out = HashMap::new();
    for (ru, en) in include_str!("../i18n/en.tsv").lines().filter(|l| !l.trim_start().starts_with('#')).filter_map(|l| l.split_once('\t')) {
        out.entry(en).or_insert(ru);
    }
    out
});

/// A text with values, cut at them: what stands between, and which value
/// goes where.
struct Shape {
    ru: &'static str,
    parts: Vec<&'static str>,
    order: Vec<usize>,
    letters: usize,
}

static SHAPES: LazyLock<Vec<Shape>> = LazyLock::new(|| {
    let mut out: Vec<Shape> =
        EN.iter().flat_map(|(ru, en)| [(*ru, *ru), (*ru, *en)]).filter_map(|(ru, text)| shape(ru, text)).collect();
    // The text that says the most is tried first.
    out.sort_by(|a, b| b.letters.cmp(&a.letters).then(a.ru.cmp(b.ru)));
    out
});

fn shape(ru: &'static str, text: &'static str) -> Option<Shape> {
    let (mut parts, mut order, mut rest) = (Vec::new(), Vec::new(), text);
    while let Some(open) = rest.find('{') {
        let close = open + rest[open..].find('}')?;
        let inner = &rest[open + 1..close];
        order.push(if inner.is_empty() { order.len() } else { inner.parse().ok()? });
        parts.push(&rest[..open]);
        rest = &rest[close + 1..];
    }
    parts.push(rest);
    let letters = parts.iter().flat_map(|p| p.chars()).filter(|c| c.is_alphabetic()).count();
    // "{}: {}" would fit anything, and so would a text that is one short word.
    (!order.is_empty() && (letters >= 3 || ru == "{} × {} мм")).then_some(Shape { ru, parts, order, letters })
}

/// The values `text` has in the places of `s`.
fn values<'a>(s: &Shape, text: &'a str) -> Option<Vec<&'a str>> {
    let (last, first) = (s.parts.last()?, s.parts.first()?);
    let mut rest = text.strip_prefix(first)?;
    let mut out = vec![""; s.order.len()];
    for (i, slot) in s.order.iter().enumerate() {
        let end = if i + 1 == s.order.len() {
            rest.ends_with(last).then(|| rest.len() - last.len())?
        } else {
            rest.find(s.parts[i + 1])?
        };
        if end == 0 {
            return None;
        }
        *out.get_mut(*slot)? = &rest[..end];
        rest = &rest[(end + s.parts[i + 1].len()).min(rest.len())..];
    }
    Some(out)
}

/// An error in the current language. Errors come as ready text: from the
/// library crates (which know no languages), from the system, or as
/// "name: cause" with a cause of either kind. What is not ours stays.
pub fn say(error: impl Display) -> String {
    say_text(&error.to_string(), 0)
}

fn say_text(text: &str, depth: usize) -> String {
    if depth > 6 || text.len() > 4096 {
        return text.into();
    }
    if let Some(known) = exact(text).or_else(|| RU_OF.get(text).map(|ru| tr(ru))) {
        return known.into();
    }
    for s in SHAPES.iter() {
        if let Some(mut got) = values(s, text).map(|v| v.into_iter().map(str::to_string).collect::<Vec<_>>()) {
            // The value after the last colon is the cause; others are names.
            if let Some(slot) = s.ru.ends_with(": {}").then(|| got.len() - 1) {
                got[slot] = say_text(&got[slot], depth + 1);
            }
            let args: Vec<&dyn Display> = got.iter().map(|v| v as &dyn Display).collect();
            return trf(s.ru, &args);
        }
    }
    if let Some(known) = system(text) {
        return known;
    }
    match text.split_once(": ") {
        Some((name, cause)) => format!("{name}: {}", say_text(cause, depth + 1)),
        None => text.into(),
    }
}

/// "Permission denied (os error 13)": the system says it in its own language.
fn system(text: &str) -> Option<String> {
    use std::io::ErrorKind as K;
    let number = text.strip_suffix(')')?.rsplit_once("(os error ")?.1;
    let code: i32 = number.parse().ok()?;
    // "file.txt: Permission denied (os error 13)" keeps its name.
    if text.split_once(": ").is_some_and(|(_, cause)| cause.contains("(os error ")) {
        return None;
    }
    let what = match std::io::Error::from_raw_os_error(code).kind() {
        K::NotFound => tr("файл или папка не найдены"),
        K::PermissionDenied => tr("нет доступа"),
        K::AlreadyExists => tr("такое имя уже есть"),
        K::StorageFull => tr("на диске не осталось места"),
        K::QuotaExceeded => tr("превышена квота диска"),
        K::ReadOnlyFilesystem => tr("диск только для чтения"),
        K::DirectoryNotEmpty => tr("папка не пуста"),
        K::IsADirectory => tr("это папка, а не файл"),
        K::NotADirectory => tr("это не папка"),
        K::InvalidFilename => tr("недопустимое имя"),
        K::FileTooLarge => tr("файл слишком большой для этого диска"),
        K::ResourceBusy | K::ExecutableFileBusy => tr("занято другой программой"),
        K::CrossesDevices => tr("это другой диск"),
        K::TooManyLinks => tr("слишком много ссылок на файл"),
        K::TimedOut => tr("время ожидания истекло"),
        K::ConnectionRefused => tr("сервер отклонил подключение"),
        K::ConnectionReset | K::ConnectionAborted | K::BrokenPipe => tr("соединение оборвалось"),
        K::NotConnected | K::NetworkDown | K::NetworkUnreachable => tr("нет сети"),
        K::HostUnreachable => tr("сервер недоступен"),
        K::AddrInUse => tr("порт занят другой программой"),
        _ if cfg!(windows) && matches!(code, 32 | 33) => tr("занято другой программой"),
        _ => return None,
    };
    Some(format!("{what} (os error {code})"))
}

fn fill(template: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut next = 0;
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open].replace("}}", "}"));
        let after = &rest[open + 1..];
        // "{{" is a literal brace.
        if let Some(stripped) = after.strip_prefix('{') {
            out.push('{');
            rest = stripped;
            continue;
        }
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let inner = &after[..close];
        let ix = if inner.is_empty() {
            next += 1;
            Some(next - 1)
        } else {
            inner.parse::<usize>().ok()
        };
        match ix.and_then(|i| args.get(i)) {
            Some(v) => out.push_str(&v.to_string()),
            None => {
                out.push('{');
                out.push_str(inner);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(&rest.replace("}}", "}"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_language_json() {
        let l = parse_lang(r#"{"name":"Deutsch","strings":{"Открыть":"Öffnen","Пусто":"","Число":5}}"#).unwrap();
        assert_eq!(l.name, "Deutsch");
        assert_eq!(l.strings.len(), 1);
        assert!(parse_lang("{}").is_err() && parse_lang("nope").is_err());
        assert!(parse_lang(r#"{"name":"X"}"#).is_err());
        assert!(parse_lang(r#"{"name":" ","strings":{}}"#).is_err());
    }

    #[test]
    fn user_languages_ignores_catalog_manifest_dotfile() {
        let root = std::env::temp_dir().join(format!(
            "folderfox-i18n-user-langs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join(".catalog-manifest.json"),
            r#"{"name":"Catalog","strings":{}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("xx.json"),
            r#"{"name":"Custom","strings":{}}"#,
        )
        .unwrap();
        std::fs::write(root.join("broken.json"), "{not json").unwrap();
        let (found, errors) = user_languages_in(&root);
        assert_eq!(found, vec![("xx".to_string(), "Custom".to_string())]);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].starts_with("broken.json:"), "{errors:?}");
        assert!(!errors.iter().any(|e| e.contains("catalog-manifest")), "{errors:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn falls_back_to_english_then_russian() {
        let ru_en = EN.iter().next().map(|(k, v)| (*k, *v)).unwrap();
        let mut t: Table = HashMap::new();
        assert_eq!(resolve(Some(&t), ru_en.0), ru_en.1);
        t.insert(ru_en.0.to_string(), "mine");
        assert_eq!(resolve(Some(&t), ru_en.0), "mine");
        assert_eq!(resolve(Some(&t), "нет такой строки в таблице"), "нет такой строки в таблице");
        assert_eq!(resolve(None, ru_en.0), ru_en.1);
        assert!(valid_code("de-DE") && !valid_code("../x") && !valid_code(""));
    }

    #[test]
    fn fills_values() {
        assert_eq!(fill("Файлов: {} · папок: {}", &[&3, &"2"]), "Файлов: 3 · папок: 2");
        assert_eq!(fill("{1} of {0}", &[&"a", &"b"]), "b of a");
        assert_eq!(fill("{{x}} {}", &[&1]), "{x} 1");
        assert_eq!(fill("no {} value", &[]), "no {} value");
    }

    /// German and Simplified Chinese entries that are present must be valid
    /// and preserve placeholders; missing keys fall back to English at runtime
    /// so adding a new UI string never blocks CI on every language table.
    #[test]
    fn builtin_languages_entries_are_valid_and_keep_placeholders() {
        let en = parse(include_str!("../i18n/en.tsv"));
        for (code, text) in [("de", include_str!("../i18n/de.tsv")), ("zh", include_str!("../i18n/zh.tsv"))] {
            let table = parse(text);
            assert!(!table.is_empty(), "{code}: translation table is empty");
            for (ru, translated) in table.iter() {
                assert!(en.contains_key(ru), "{code}: unknown key not in en.tsv: {ru:?}");
                assert!(!translated.trim().is_empty(), "{code}: empty translation for {ru:?}");
                assert_eq!(
                    translated.matches("{}").count(),
                    ru.matches("{}").count(),
                    "{code}: {{}} placeholder count differs for {ru:?} => {translated:?}"
                );
                let braces = |s: &str| s.matches('{').count();
                assert_eq!(
                    braces(translated),
                    braces(ru),
                    "{code}: placeholder count differs for {ru:?} => {translated:?}"
                );
                assert!(!translated.contains('\t') && !translated.contains('\n'), "{code}: bad character in {ru:?}");
            }
        }
    }

    #[test]
    fn builtin_tsv_files_have_no_duplicate_keys_and_match_en_coverage() {
        use std::collections::HashSet;

        fn tsv_keys(name: &str, text: &'static str) -> HashSet<&'static str> {
            let mut keys = HashSet::new();
            for (i, line) in text.lines().enumerate() {
                if line.trim().is_empty() || line.trim_start().starts_with('#') {
                    continue;
                }
                let (key, value) =
                    line.split_once('\t').unwrap_or_else(|| panic!("{name}:{}: missing tab", i + 1));
                assert!(!key.is_empty() && !value.is_empty(), "{name}:{}: empty key or value", i + 1);
                assert!(!value.contains('\t'), "{name}:{}: extra tab", i + 1);
                assert!(keys.insert(key), "{name}:{}: duplicate key {key:?}", i + 1);
            }
            keys
        }

        let en = tsv_keys("en.tsv", include_str!("../i18n/en.tsv"));
        let de = tsv_keys("de.tsv", include_str!("../i18n/de.tsv"));
        let zh = tsv_keys("zh.tsv", include_str!("../i18n/zh.tsv"));
        assert!(!en.is_empty());
        for (name, keys) in [("de.tsv", &de), ("zh.tsv", &zh)] {
            let mut missing: Vec<&str> = en.difference(keys).copied().collect();
            missing.sort_unstable();
            assert!(missing.is_empty(), "{name} is missing keys from en.tsv: {missing:?}");
        }
    }

    /// Every `tr("…")` / `trf("…")` in the sources has an English line, and
    /// both sides use the same placeholders.
    #[test]
    fn english_covers_the_sources() {
        let en = parse(include_str!("../i18n/en.tsv"));
        let mut missing = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))];
        let re = regex::Regex::new(r#"\btrf?\(\s*"((?:[^"\\]|\\.)*)""#).unwrap();
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") && !p.ends_with("i18n.rs") {
                    let text = std::fs::read_to_string(&p).unwrap();
                    for c in re.captures_iter(&text) {
                        // Rust string escapes as they appear in the source.
                        let key = c[1].replace("\\\"", "\"").replace("\\\\", "\\").replace("\\n", "\n");
                        match en.get(key.as_str()) {
                            None => missing.push(format!("{}: {key}", p.display())),
                            Some(t) => {
                                let count = |s: &str| s.matches('{').count();
                                if count(&key) != count(t) {
                                    missing.push(format!("placeholders differ: {key} => {t}"));
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(missing.is_empty(), "no English for:\n{}", missing.join("\n"));
    }

    /// The sources of the program and its crates without their tests.
    fn sources() -> Vec<(String, String)> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut stack = vec![root.join("src"), root.join("crates")];
        let mut out = Vec::new();
        while let Some(dir) = stack.pop() {
            for p in std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()) {
                if p.is_dir() {
                    if !p.ends_with("tests") {
                        stack.push(p);
                    }
                } else if p.extension().is_some_and(|x| x == "rs") {
                    // CRLF checkouts (Windows, autocrlf) split on the same marker.
                    let text = std::fs::read_to_string(&p).unwrap().replace("\r\n", "\n");
                    let code = text.split("#[cfg(test)]\nmod ").next().unwrap();
                    let code: String =
                        code.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
                    let name = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                    out.push((name, code));
                }
            }
        }
        out
    }

    /// `format!` places ("{e:?}") as the table has them ("{}").
    fn as_key(literal: &str) -> String {
        let place = regex::Regex::new(r"\{[^{}]*\}").unwrap();
        let joined = regex::Regex::new(r"\\\n\s*").unwrap().replace_all(literal, "").into_owned();
        place.replace_all(&joined.replace("\\\"", "\"").replace("\\\\", "\\"), "{}").into_owned()
    }

    #[test]
    fn ready_texts_are_translated() {
        let ru = |text: &str| say_text(text, 0);
        // The test runs in Russian: English texts become Russian ones.
        assert_eq!(ru("SFTP connect nas:22: the shell does not respond"), "SFTP, подключение к nas:22: Проводник не отвечает");
        assert_eq!(ru("a.txt: file not found"), "a.txt: файл не найден");
        assert_eq!(ru("v1.0 is not newer than v2.0"), "v1.0 не новее v2.0");
        // Ours already, a name, nothing known: as it was.
        assert_eq!(ru("S3: получено 1 из 2 байт"), "S3: получено 1 из 2 байт");
        assert_eq!(ru("Archive: boom"), "Archive: boom");
        assert_eq!(ru(""), "");
        assert_eq!(label("Image"), RU_OF.get("Image").copied().unwrap_or("Image"));
        assert_eq!((copy_suffix(1), copy_suffix(3)), (" (копия)".into(), " (копия 3)".into()));
        #[cfg(unix)]
        {
            assert_eq!(ru("a.txt: Permission denied (os error 13)"), "a.txt: нет доступа (os error 13)");
            assert_eq!(ru("odd (os error 9999)"), "odd (os error 9999)");
        }
    }

    #[test]
    fn values_follow_their_numbers() {
        let s = shape("k", "{1} of {0}, all").unwrap();
        assert_eq!(values(&s, "b of a, all"), Some(vec!["a", "b"]));
        assert_eq!(values(&s, "b of , all"), None);
        assert_eq!(values(&s, "b for a, all"), None);
        assert!(shape("k", "{}: {}").is_none());
    }

    /// A Russian text anywhere in the code has an English one: a library
    /// crate cannot call `tr`, its texts go through `say` / `label`.
    #[test]
    fn no_russian_without_english() {
        // Not texts of the window: sample data, input in both languages,
        // tables that hold every language themselves.
        const OWN: &[&str] = &[
            "src/i18n.rs",
            "src/devdata.rs",
            "src/disk_tree.rs",
            "src/viewers/numfmt.rs",
            "src/viewers/font.rs",
            "crates/folderfox-setup/src/i18n.rs",
            "crates/folderfox-core/src/layouts.rs",
        ];
        const PARTS: &[&str] = &["парол"];
        let keys: std::collections::HashSet<String> = EN.keys().map(|k| as_key(k)).collect();
        let re = regex::Regex::new(r#""((?:[^"\\]|\\[\s\S])*)""#).unwrap();
        let cyrillic = |s: &str| s.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c));
        let mut missing = Vec::new();
        for (name, code) in sources().iter().filter(|(n, _)| !OWN.contains(&n.as_str())) {
            for c in re.captures_iter(code).filter(|c| cyrillic(&c[1])) {
                let key = as_key(&c[1]);
                if !keys.contains(&key) && !PARTS.contains(&key.as_str()) {
                    missing.push(format!("{name}: {key}"));
                }
            }
        }
        assert!(missing.is_empty(), "no English for:\n{}", missing.join("\n"));
    }

    /// An English error has a Russian text, so that a Russian window does
    /// not show it as it is.
    #[test]
    fn no_english_error_without_russian() {
        // Programs without a window of the app, and talk between processes.
        const OWN: &[&str] = &[
            "crates/folderfox-setup/",
            "crates/folderfox-preview-protocol/",
            "crates/folderfox-win/src/lockers.rs",
            "src/instance.rs",
            "src/api.rs",
        ];
        // Names of system calls and protocols: the same in every language.
        const AS_IS: &[&str] = &[
            "LIMIT_EXCEEDED",
            "{} wrong password",
            "mpv_create",
            "null pidl",
            "null IStream",
            "empty HGLOBAL",
            "unsupported TYMED",
            "GetData: {}",
            "OleGetClipboard: {}",
            "IStream::Read failed: {}",
            "CryptProtectData failed: {}",
            "CryptUnprotectData failed: {}",
            "FSCTL_QUERY_USN_JOURNAL: {}",
            "STA error: {}",
            "RegCreateKeyExW({}): {}",
            "RegSetValueExW({}): {}",
            "SFTP: {}",
            "Cloudreve: {}",
            "Cloudreve {}: {}",
            "Immich ({}): {}",
            "rar: {}",
            "{} (gio: {})",
        ];
        let known: std::collections::HashSet<String> =
            templates().map(as_key).collect();
        let res = [
            r#"(?:\bErr|\bok_or|\bbail)\(\s*(?:format!\(\s*)?"((?:[^"\\]|\\.)*)""#,
            r#"\bok_or_else\(\|\|\s*(?:format!\(\s*)?"((?:[^"\\]|\\.)*)""#,
            r#"\bmap_err\(\|\w+(?::[^|]*)?\|\s*format!\(\s*"((?:[^"\\]|\\.)*)""#,
        ]
        .map(|r| regex::Regex::new(r).unwrap());
        let mut missing = Vec::new();
        for (name, code) in sources().iter().filter(|(n, _)| !OWN.iter().any(|o| n.starts_with(o))) {
            for c in res.iter().flat_map(|r| r.captures_iter(code)) {
                let key = as_key(&c[1]);
                let words = key.split(|c: char| !c.is_ascii_alphabetic()).any(|w| w.len() > 2);
                if words && !known.contains(&key) && !AS_IS.contains(&key.as_str()) {
                    missing.push(format!("{name}: {key}"));
                }
            }
        }
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "no Russian for:\n{}", missing.join("\n"));
    }

    /// The switches of the settings take their texts as plain arguments.
    #[test]
    fn english_covers_the_settings_pages() {
        let en = parse(include_str!("../i18n/en.tsv"));
        let re = regex::Regex::new(r#""((?:[^"\\\n]|\\.)*[а-яё](?:[^"\\\n]|\\.)*)""#).unwrap();
        let missing: Vec<String> = [include_str!("settings_pages.rs"), include_str!("settings.rs")]
            .iter()
            .flat_map(|text| re.captures_iter(text))
            .map(|c| c[1].replace("\\\"", "\"").replace("\\\\", "\\"))
            .filter(|key| !en.contains_key(key.as_str()))
            .collect();
        assert!(missing.is_empty(), "no English for:\n{}", missing.join("\n"));
    }

    /// Strings that live in static tables (and are translated where shown)
    /// have English lines too.
    #[test]
    fn english_covers_static_tables() {
        let en = parse(include_str!("../i18n/en.tsv"));
        let mut keys: Vec<&str> = Vec::new();
        for (_, label, hint) in crate::preview::KINDS {
            keys.push(label);
            keys.push(hint);
        }
        for def in crate::keymap::actions() {
            keys.push(def.label);
            keys.push(def.group);
        }
        keys.extend(crate::keymap::GROUPS);
        keys.extend(crate::settings::ACCENTS.iter().map(|(name, _)| *name));
        keys.extend(crate::themes::ROLES.iter().map(|(_, name)| *name));
        keys.extend(crate::themes::PRESETS.iter().map(|p| p.name));
        keys.extend(crate::pane::COLUMNS);
        keys.extend(["Б", "КБ", "МБ", "ГБ", "ТБ"]);
        // Category labels are translated inside `label()`: compare with Russian.
        let cat: Vec<&str> = crate::fs::Category::ALL.iter().map(|c| c.label()).collect();
        keys.extend(cat);
        let missing: Vec<&&str> =
            keys.iter().filter(|k| k.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c)) && !en.contains_key(**k)).collect();
        assert!(missing.is_empty(), "no English for: {missing:?}");
    }
}
