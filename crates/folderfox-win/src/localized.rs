//! Localized folder display names from `desktop.ini` (`LocalizedResourceName`),
//! matching Windows Explorer (e.g. `Users` -> `Пользователи`, `Downloads` -> `Загрузки`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use windows::Win32::UI::Shell::SHLoadIndirectString;
use windows::core::PCWSTR;

use crate::wide::{from_wide, wide};

static CACHE: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);

/// Resolves an indirect string like `@%SystemRoot%\system32\shell32.dll,-21770`.
pub fn resolve_indirect(reference: &str) -> Option<String> {
    let src = wide(reference);
    let mut buf = [0u16; 260];
    unsafe { SHLoadIndirectString(PCWSTR(src.as_ptr()), &mut buf, None).ok()? };
    let s = from_wide(&buf);
    (!s.is_empty()).then_some(s)
}

/// Expands `%ENV%` references in a Windows string.
pub fn expand_env(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var = &after[..end];
            if !var.is_empty()
                && let Ok(val) = std::env::var(var)
            {
                out.push_str(&val);
            } else {
                out.push('%');
                out.push_str(var);
                out.push('%');
            }
            rest = &after[end + 1..];
        } else {
            out.push('%');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Returns the localized display name for `dir` if its `desktop.ini` defines
/// `LocalizedResourceName`. Cached in memory; skip calling on network paths.
pub fn folder_label(dir: &Path) -> Option<String> {
    let key = dir.to_string_lossy().to_ascii_lowercase();
    if let Ok(guard) = CACHE.lock()
        && let Some(cached) = guard.as_ref().and_then(|m| m.get(&key))
    {
        return cached.clone();
    }
    let label = read_desktop_ini(dir);
    if let Ok(mut guard) = CACHE.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        if map.len() > 4096 {
            map.clear();
        }
        map.insert(key, label.clone());
    }
    label
}

/// A localized-name config is tiny; never read an arbitrarily huge file.
const MAX_DESKTOP_INI_BYTES: u64 = 64 * 1024;

fn read_desktop_ini(dir: &Path) -> Option<String> {
    use std::io::Read as _;
    let ini = dir.join("desktop.ini");
    let mut bytes = Vec::new();
    std::fs::File::open(&ini)
        .ok()?
        .take(MAX_DESKTOP_INI_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = if bytes.starts_with(&[0xFF, 0xFE]) {
        let words: Vec<u16> = bytes[2..]
            .as_chunks::<2>().0.iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&words)
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&bytes[3..]).into_owned()
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };

    let mut in_shell = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            in_shell = t.eq_ignore_ascii_case("[.ShellClassInfo]");
            continue;
        }
        if !in_shell {
            continue;
        }
        if let Some((k, v)) = t.split_once('=')
            && k.trim().eq_ignore_ascii_case("LocalizedResourceName")
        {
            let v = v.trim();
            if v.starts_with('@') {
                return resolve_indirect(v);
            }
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}
