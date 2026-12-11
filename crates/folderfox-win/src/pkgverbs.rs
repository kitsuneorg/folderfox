//! Modern Windows 11 context menu verbs (`IExplorerCommand`) declared in
//! packaged apps' `AppxManifest.xml` (Windows Terminal, Notepad++, NanaZip,
//! VS Code, PowerToys, etc.).
//!
//! Classic `IContextMenu` does not expose these verbs; this module discovers
//! them from `HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages`
//! and invokes them cleanly on the shared STA thread.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance, CoTaskMemFree,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IExplorerCommand, ILCreateFromPathW, ILFree, IShellItemArray,
    SHCreateShellItemArrayFromIDLists,
};
use windows::core::{GUID, PCWSTR, PWSTR};

use crate::wide::{from_wide, wide};

const PACKAGES_KEY: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredVerb {
    pub clsid: GUID,
    pub types: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ModernVerb {
    pub index: usize,
    pub title: String,
    pub clsid: GUID,
}

thread_local! {
    static LIVE_COMMANDS: RefCell<Vec<(IExplorerCommand, Option<IShellItemArray>)>> = const { RefCell::new(Vec::new()) };
}

/// Parses `windows.fileExplorerContextMenus` `<Verb Clsid="..." />` entries from `AppxManifest.xml`.
pub fn parse_manifest(xml: &str) -> Vec<DeclaredVerb> {
    let mut out: Vec<DeclaredVerb> = Vec::new();
    let mut in_menus = false;
    let mut item_type: Option<String> = None;
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        let Some(len) = rest[start..].find('>') else { break };
        let tag = &rest[start + 1..start + len];
        rest = &rest[start + len + 1..];
        let closing = tag.starts_with('/');
        let t = tag.trim_start_matches('/');
        let raw_name = t.split(|c: char| c.is_whitespace() || c == '/' || c == '>').next().unwrap_or("");
        let name = raw_name.rsplit(':').next().unwrap_or(raw_name);
        match (name, closing) {
            ("Extension", false) if xml_attr(tag, "Category") == Some("windows.fileExplorerContextMenus") => {
                in_menus = true;
            }
            ("Extension", true) => {
                in_menus = false;
                item_type = None;
            }
            ("ItemType", false) if in_menus => {
                item_type = xml_attr(tag, "Type").map(str::to_string);
            }
            ("ItemType", true) => item_type = None,
            ("Verb", false) if in_menus => {
                let (Some(it), Some(id)) = (item_type.clone(), xml_attr(tag, "Clsid")) else {
                    continue;
                };
                let Ok(clsid) = GUID::try_from(id.trim_matches(|c| c == '{' || c == '}')) else {
                    continue;
                };
                if let Some(existing) = out.iter_mut().find(|v| v.clsid == clsid) {
                    if !existing.types.contains(&it) {
                        existing.types.push(it);
                    }
                } else {
                    out.push(DeclaredVerb { clsid, types: vec![it] });
                }
            }
            _ => {}
        }
    }
    out
}

fn xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag;
    while let Some(i) = rest.find(name) {
        let before = rest[..i].chars().last();
        let after = &rest[i + name.len()..];
        if before.is_some_and(|c| c.is_whitespace())
            && let Some(v) = after.trim_start().strip_prefix('=')
        {
            let v = v.trim_start();
            let q = v.chars().next()?;
            if q == '"' || q == '\'' {
                let v = &v[1..];
                return v.find(q).map(|end| &v[..end]);
            }
        }
        rest = after;
    }
    None
}

/// Discovers all declared Win11 `IExplorerCommand` verbs from installed packages.
pub fn scan_declared() -> Vec<DeclaredVerb> {
    let mut out = Vec::new();
    let kw = wide(PACKAGES_KEY);
    let mut root = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(kw.as_ptr()), Some(0), KEY_READ, &mut root) }.is_err() {
        return out;
    }
    let mut idx = 0u32;
    let mut name_buf = [0u16; 256];
    loop {
        let mut nlen = name_buf.len() as u32;
        if unsafe { RegEnumKeyExW(root, idx, Some(PWSTR(name_buf.as_mut_ptr())), &mut nlen, None, None, None, None) }.is_err() {
            break;
        }
        idx += 1;
        let pkg = String::from_utf16_lossy(&name_buf[..nlen as usize]);
        let pw = wide(&pkg);
        let mut pk = HKEY::default();
        if unsafe { RegOpenKeyExW(root, PCWSTR(pw.as_ptr()), Some(0), KEY_READ, &mut pk) }.is_ok() {
            if let Some(folder) = reg_get_str(pk, "PackageRootFolder") {
                let manifest = Path::new(&folder).join("AppxManifest.xml");
                if let Ok(xml) = std::fs::read_to_string(&manifest) {
                    for v in parse_manifest(&xml) {
                        if !out.iter().any(|x: &DeclaredVerb| x.clsid == v.clsid) {
                            out.push(v);
                        }
                    }
                }
            }
            unsafe { let _ = RegCloseKey(pk); }
        }
    }
    unsafe { let _ = RegCloseKey(root); }
    out
}

fn reg_get_str(key: HKEY, name: &str) -> Option<String> {
    let nw = wide(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut len = 0u32;
    unsafe { RegQueryValueExW(key, PCWSTR(nw.as_ptr()), None, Some(&mut ty), None, Some(&mut len)) }.ok().ok()?;
    if len < 2 { return None; }
    let mut buf = vec![0u8; len as usize];
    unsafe { RegQueryValueExW(key, PCWSTR(nw.as_ptr()), None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut len)) }.ok().ok()?;
    let words: Vec<u16> = buf.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(from_wide(&words))
}

fn applies(types: &[String], items: &[PathBuf], background: bool) -> bool {
    let has = |t: &str| types.iter().any(|x| x.eq_ignore_ascii_case(t));
    if background {
        return has(r"Directory\Background");
    }
    !items.is_empty()
        && items.iter().all(|p| {
            if p.parent().is_none() {
                has("Drive") || has("Directory")
            } else if p.is_dir() {
                has("Directory") || has("Folder")
            } else {
                has("*") || p.extension().is_some_and(|e| has(&format!(".{}", e.to_string_lossy())))
            }
        })
}

/// Queries live Windows 11 verbs applicable to `items` (runs on shared STA thread).
pub fn query_for_items(items: Vec<PathBuf>, background: bool) -> Vec<ModernVerb> {
    let declared = scan_declared();
    let matching: Vec<GUID> = declared
        .into_iter()
        .filter(|d| applies(&d.types, &items, background))
        .map(|d| d.clsid)
        .collect();
    if matching.is_empty() {
        return Vec::new();
    }
    crate::sta::call(Duration::from_secs(3), Duration::from_secs(4), move |_| unsafe {
        let arr = make_shell_array(&items);
        let mut live = Vec::new();
        let mut verbs = Vec::new();
        for clsid in matching {
            let Ok(cmd): windows::core::Result<IExplorerCommand> =
                CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER)
            else {
                continue;
            };
            let state = cmd.GetState(arr.as_ref(), false).unwrap_or(0);
            // ECS_HIDDEN (0x2) | ECS_DISABLED (0x1)
            if state & 0x3 != 0 {
                continue;
            }
            let title = cmd
                .GetTitle(arr.as_ref())
                .ok()
                .and_then(|pw| {
                    let s = pw.to_string().ok();
                    CoTaskMemFree(Some(pw.0 as *const _));
                    s
                })
                .unwrap_or_default();
            if title.trim().is_empty() {
                continue;
            }
            let index = live.len();
            live.push((cmd, arr.clone()));
            verbs.push(ModernVerb { index, title, clsid });
        }
        LIVE_COMMANDS.with(|c| *c.borrow_mut() = live);
        verbs
    })
    .unwrap_or_default()
}

/// Invokes a previously queried modern Win11 verb by its `index`.
pub fn invoke(index: usize) -> bool {
    crate::sta::post(move |_| {
        LIVE_COMMANDS.with(|c| {
            if let Some((cmd, arr)) = c.borrow().get(index) {
                let _ = unsafe { cmd.Invoke(arr.as_ref(), None) };
            }
        });
    })
}

pub(crate) unsafe fn make_shell_array<P: AsRef<Path>>(items: &[P]) -> Option<IShellItemArray> {
    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::new();
    for p in items {
        let w = wide(p.as_ref());
        let pidl = unsafe { ILCreateFromPathW(PCWSTR(w.as_ptr())) };
        if !pidl.is_null() {
            pidls.push(pidl);
        }
    }
    if pidls.is_empty() {
        return None;
    }
    let consts: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const _).collect();
    let arr = unsafe { SHCreateShellItemArrayFromIDLists(&consts) }.ok();
    for p in pidls {
        unsafe { ILFree(Some(p)) };
    }
    arr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_appx_context_menu_verbs() {
        let xml = r#"
        <desktop4:Extension Category="windows.fileExplorerContextMenus">
          <desktop4:FileExplorerContextMenus>
            <desktop5:ItemType Type="Directory">
              <desktop5:Verb Id="OpenTerminalHere" Clsid="9f156763-7844-4dc4-b2b1-901f640f5155" />
            </desktop5:ItemType>
          </desktop4:FileExplorerContextMenus>
        </desktop4:Extension>"#;
        let verbs = parse_manifest(xml);
        assert_eq!(verbs.len(), 1);
        assert_eq!(verbs[0].types, vec!["Directory"]);
    }
}
