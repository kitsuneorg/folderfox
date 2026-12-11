//! Applications registered for a file type (`SHAssocEnumHandlers`), as in the
//! "Open with" menu of Explorer. Calls run on the shared STA thread and may
//! block; never on the GPUI thread.

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
use windows::Win32::UI::Shell::{ASSOC_FILTER_RECOMMENDED, BHID_DataObject, IAssocHandler, SHAssocEnumHandlers};
use windows::core::{HSTRING, PWSTR};

use crate::localized::{expand_env, resolve_indirect};
use crate::sta;

/// More than this is not a menu any more.
const MAX: usize = 16;

#[derive(Clone, Debug)]
pub struct Handler {
    /// Full path of the program, or the id of a packaged app.
    pub name: String,
    /// The name shown to people.
    pub label: String,
    /// The file that holds the icon (a program or a picture).
    pub icon: Option<PathBuf>,
}

unsafe fn take(s: PWSTR) -> String {
    let text = unsafe { s.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(s.0 as _)) };
    text
}

fn each(ext: &str, mut f: impl FnMut(&IAssocHandler) -> bool) {
    let ext = HSTRING::from(format!(".{ext}"));
    let Ok(list) = (unsafe { SHAssocEnumHandlers(&ext, ASSOC_FILTER_RECOMMENDED) }) else { return };
    for _ in 0..MAX {
        let mut one = [None];
        let mut got = 0;
        if unsafe { list.Next(&mut one, Some(&mut got)) }.is_err() || got == 0 {
            return;
        }
        if let Some(h) = &one[0]
            && !f(h)
        {
            return;
        }
    }
}

fn icon_of(h: &IAssocHandler) -> Option<PathBuf> {
    let (mut path, mut index) = (PWSTR::null(), 0);
    unsafe { h.GetIconLocation(&mut path, &mut index) }.ok()?;
    if path.is_null() {
        return None;
    }
    let text = unsafe { take(path) };
    let text = if text.starts_with('@') { resolve_indirect(&text)? } else { expand_env(&text) };
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// Applications for files with the extension `ext`, the default one first.
pub fn list(ext: &str) -> Vec<Handler> {
    if ext.is_empty() {
        return Vec::new();
    }
    let ext = ext.to_string();
    sta::call(Duration::from_millis(400), Duration::from_millis(1200), move |_| {
        let mut out: Vec<Handler> = Vec::new();
        each(&ext, |h| {
            // Each text is taken (and freed) even when the other is missing.
            let name = unsafe { h.GetName() }.ok().map(|n| unsafe { take(n) });
            let label = unsafe { h.GetUIName() }.ok().map(|l| unsafe { take(l) });
            let (Some(name), Some(label)) = (name, label) else { return true };
            if !label.is_empty() && !out.iter().any(|o| o.name == name) {
                out.push(Handler { name, label, icon: icon_of(h) });
            }
            true
        });
        out
    })
    .unwrap_or_default()
}

/// Opens `files` (all of the type `ext`) with the handler called `name`.
pub fn open(ext: &str, name: &str, files: &[PathBuf]) -> Result<(), String> {
    let (ext, name, files) = (ext.to_string(), name.to_string(), files.to_vec());
    sta::call(Duration::from_secs(3), Duration::from_secs(20), move |_| {
        let mut result = Err("application not found".to_string());
        each(&ext, |h| {
            let same = unsafe { h.GetName() }.is_ok_and(|n| unsafe { take(n) } == name);
            if same {
                result = run(h, &files);
            }
            !same
        });
        result
    })
    .map_err(|_| "the shell does not respond".to_string())?
}

fn run(h: &IAssocHandler, files: &[PathBuf]) -> Result<(), String> {
    let refs: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
    let array = unsafe { crate::pkgverbs::make_shell_array(&refs) }.ok_or("file not found")?;
    unsafe {
        let data: IDataObject = array.BindToHandler(None, &BHID_DataObject).map_err(|e| e.message())?;
        h.Invoke(&data).map_err(|e| e.message())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_files_have_an_application() {
        let apps = list("txt");
        assert!(!apps.is_empty());
        assert!(apps.iter().all(|a| !a.label.is_empty() && !a.name.is_empty()));
        assert!(list("").is_empty());
    }

    #[test]
    fn an_unknown_application_is_an_error() {
        assert!(open("txt", "no such application", &[]).is_err());
    }
}
