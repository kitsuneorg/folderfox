//! Interface language. Russian strings in the code are the keys. English
//! comes from `i18n/en.tsv` (`russian<TAB>english`, `#` comments), compiled
//! in. Other languages are user files `<config>/FolderFox/i18n/<code>.json`:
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
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{LazyLock, Mutex, RwLock};

/// Built-in languages: code, name in that language.
pub const LANGUAGES: &[(&str, &str)] = &[("ru", "Русский"), ("en", "English")];

/// Largest language file read, and limits on its content.
const MAX_FILE: u64 = 4 << 20;
const MAX_STRINGS: usize = 50_000;
const MAX_STRING_LEN: usize = 8192;

/// 0 = Russian, 1 = English, 2 = a user language in `USER`.
static MODE: AtomicU8 = AtomicU8::new(0);

type Table = HashMap<String, &'static str>;

/// The loaded user language. Swapped as a whole on a language change; the
/// strings are leaked (a few per language switch, bounded by the file limits),
/// so `tr` can keep returning `&'static str`.
static USER: RwLock<Option<&'static Table>> = RwLock::new(None);

/// Leaked tables per language code with a hash of the file they came from, so
/// switching back to a language reuses its table instead of leaking another.
static LEAKED: Mutex<Option<HashMap<String, (u64, &'static Table)>>> = Mutex::new(None);

static EN: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| parse(include_str!("../i18n/en.tsv")));

fn parse(text: &'static str) -> HashMap<&'static str, &'static str> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .filter(|(ru, en)| !ru.is_empty() && !en.is_empty())
        .collect()
}

/// `<config>/FolderFox/i18n`.
pub fn dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("FolderFox").join("i18n"))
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
fn read_lang_text(code: &str) -> Result<String, String> {
    if !valid_code(code) {
        return Err("bad code".into());
    }
    let path = dir().ok_or("no config dir")?.join(format!("{code}.json"));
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

fn read_lang(code: &str) -> Result<UserLang, String> {
    parse_lang(&read_lang_text(code)?)
}

/// The user languages found: (code, name) of the valid files and a short
/// line for each invalid one. Built-in codes and `template` are skipped.
pub fn user_languages() -> (Vec<(String, String)>, Vec<String>) {
    let (mut found, mut errors) = (Vec::new(), Vec::new());
    let Some(entries) = dir().and_then(|d| std::fs::read_dir(d).ok()) else { return (found, errors) };
    for e in entries.flatten().take(200) {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Some(code) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
        if code == "template" || LANGUAGES.iter().any(|(c, _)| *c == code) {
            continue;
        }
        match read_lang(&code) {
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
/// English otherwise. Used as the default until the user picks one.
pub fn system_language() -> &'static str {
    #[cfg(windows)]
    {
        // SAFETY: no arguments, returns the user's UI language id.
        let lang = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
        if lang & 0x3ff == 0x19 { "ru" } else { "en" }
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

/// `ru_RU.UTF-8`, `ru`, `ru-RU` -> "ru"; anything else (incl. C/POSIX) -> "en".
#[cfg_attr(windows, allow(dead_code))]
fn lang_of_locale(locale: &str) -> &'static str {
    let code = locale.split(['_', '-', '.', '@']).next().unwrap_or("");
    if code.eq_ignore_ascii_case("ru") { "ru" } else { "en" }
}

#[cfg(test)]
mod system_language_tests {
    use super::lang_of_locale;

    #[test]
    fn locale_names_map_to_built_in_languages() {
        for ru in ["ru_RU.UTF-8", "ru", "ru-RU", "RU_ru", "ru_UA.UTF-8@euro"] {
            assert_eq!(lang_of_locale(ru), "ru", "{ru}");
        }
        for en in ["en_US.UTF-8", "C.UTF-8", "POSIX", "", "de_DE", "rue_UA"] {
            assert_eq!(lang_of_locale(en), "en", "{en}");
        }
    }
}

/// Switches the language; an unknown or broken user language means Russian.
pub fn set_language(code: &str) {
    let mode = match code {
        "en" => 1,
        "ru" => 0,
        other => match read_lang_text(other).and_then(|t| Ok((hash_of(&t), parse_lang(&t)?))) {
            Ok((h, l)) => {
                let mut cache = LEAKED.lock().unwrap_or_else(|e| e.into_inner());
                let cache = cache.get_or_insert_with(HashMap::new);
                let table: &'static Table = match cache.get(other) {
                    Some((old, t)) if *old == h => t,
                    _ => {
                        let table: Table =
                            l.strings.into_iter().map(|(k, v)| (k, &*Box::leak(v.into_boxed_str()))).collect();
                        let t: &'static Table = Box::leak(Box::new(table));
                        cache.insert(other.to_string(), (h, t));
                        t
                    }
                };
                if let Ok(mut u) = USER.write() {
                    *u = Some(table);
                }
                2
            }
            Err(_) => 0,
        },
    };
    MODE.store(mode, Ordering::Relaxed);
}

#[allow(dead_code)]
pub fn language() -> u8 {
    MODE.load(Ordering::Relaxed)
}

/// `user` first, then English, then the Russian source.
fn resolve(user: Option<&Table>, ru: &'static str) -> &'static str {
    user.and_then(|t| t.get(ru).copied()).or_else(|| EN.get(ru).copied()).unwrap_or(ru)
}

/// The text in the current language.
pub fn tr(ru: &'static str) -> &'static str {
    match MODE.load(Ordering::Relaxed) {
        1 => EN.get(ru).copied().unwrap_or(ru),
        2 => resolve(USER.read().ok().and_then(|u| *u), ru),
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
