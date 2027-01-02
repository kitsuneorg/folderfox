//! Windows 11 modern context menu (`IExplorerCommand`) discovery and grouping.
//!
//! Registry discovery and COM queries live strictly under `#[cfg(windows)]` and
//! degrade to empty results when the shell or registry cannot be queried.
//! Cross-platform grouping and CLSID validation helpers are compiled everywhere.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// A single modern context-menu command returned by `IExplorerCommand`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModernMenuItem {
    pub id: String,
    pub title: String,
    pub app_group: String,
    pub clsid: String,
    pub enabled: bool,
    pub children: Vec<ModernMenuItem>,
}

/// Modern context-menu commands grouped under their owning application or handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModernMenuGroup {
    pub app_name: String,
    pub items: Vec<ModernMenuItem>,
}

/// Groups enabled, titled items by `app_group`, preserving insertion order.
///
/// Disabled items and items with empty or whitespace-only titles are dropped.
/// Duplicates within the same `(app_group, trimmed title)` key keep the first entry.
pub fn group_modern_items(items: Vec<ModernMenuItem>) -> Vec<ModernMenuGroup> {
    let mut groups: Vec<ModernMenuGroup> = Vec::new();
    let mut group_indices: HashMap<String, usize> = HashMap::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    for item in items {
        let trimmed_title = item.title.trim();
        if !item.enabled || trimmed_title.is_empty() {
            continue;
        }
        let dedup_key = (item.app_group.clone(), trimmed_title.to_owned());
        if !seen.insert(dedup_key) {
            continue;
        }
        if let Some(&idx) = group_indices.get(&item.app_group) {
            if let Some(group) = groups.get_mut(idx) {
                group.items.push(item);
            }
        } else {
            let idx = groups.len();
            let app_name = item.app_group.clone();
            group_indices.insert(item.app_group.clone(), idx);
            groups.push(ModernMenuGroup { app_name, items: vec![item] });
        }
    }

    groups
}

/// Parses a braced CLSID `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}` into 16 bytes
/// in canonical hex-pair order (`data1` BE, `data2` BE, `data3` BE, `data4`).
///
/// Returns `None` on wrong length, missing braces/hyphens, or non-hex bytes.
pub fn parse_clsid_braced(s: &str) -> Option<[u8; 16]> {
    let bytes = s.as_bytes();
    if bytes.len() != 38 || bytes.first() != Some(&b'{') || bytes.last() != Some(&b'}') {
        return None;
    }
    if bytes.get(9) != Some(&b'-')
        || bytes.get(14) != Some(&b'-')
        || bytes.get(19) != Some(&b'-')
        || bytes.get(24) != Some(&b'-')
    {
        return None;
    }

    let groups = [
        bytes.get(1..9)?,
        bytes.get(10..14)?,
        bytes.get(15..19)?,
        bytes.get(20..24)?,
        bytes.get(25..37)?,
    ];

    let mut out = [0u8; 16];
    let mut dst = 0usize;
    for group in groups {
        for pair in group.chunks_exact(2) {
            let hi = hex_nibble(*pair.first()?)?;
            let lo = hex_nibble(*pair.get(1)?)?;
            *out.get_mut(dst)? = (hi << 4) | lo;
            dst = dst.checked_add(1)?;
        }
    }
    (dst == 16).then_some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Discovers registered `ExplorerCommandHandler` CLSIDs from HKCR and HKCU.
///
/// Returns `(app_group, clsid)` pairs, deduplicated by uppercase CLSID.
#[cfg(windows)]
pub fn discover_registered_handlers() -> Vec<(String, String)> {
    imp::discover_registered_handlers()
}

/// Queries registered `IExplorerCommand` handlers for `paths` on an STA thread.
///
/// Returns an empty list if COM or registry access fails, or if `paths` is empty.
#[cfg(windows)]
pub fn query_modern_menu(paths: &[PathBuf]) -> Vec<ModernMenuGroup> {
    imp::query_modern_menu(paths)
}

/// Non-Windows stub: modern Explorer command handlers do not exist outside Windows.
#[cfg(not(windows))]
pub fn query_modern_menu(_paths: &[PathBuf]) -> Vec<ModernMenuGroup> {
    Vec::new()
}

#[cfg(windows)]
mod imp {
    use super::{ModernMenuGroup, ModernMenuItem, group_modern_items, parse_clsid_braced};
    use std::collections::HashSet;
    use std::path::PathBuf;
    use windows::Win32::Foundation::{ERROR_MORE_DATA, S_OK};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance, CoTaskMemFree,
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_READ, REG_EXPAND_SZ, REG_SZ,
        REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        ECS_DISABLED, ECS_HIDDEN, IExplorerCommand, ILCreateFromPathW, ILFree, IShellItemArray,
        SHCreateShellItemArrayFromIDLists,
    };
    use windows::core::{GUID, PCWSTR, PWSTR};

    const MAX_SUBKEYS_PER_ROOT: u32 = 512;
    const MAX_HANDLERS: usize = 128;
    const MAX_REG_VALUE_BYTES: u32 = 8 * 1024;
    const MAX_QUERY_PATHS: usize = 64;
    const MAX_SUBMENU_DEPTH: usize = 4;
    const MAX_SUBCOMMANDS: usize = 64;
    const MAX_TOTAL_ITEMS: usize = 256;

    const ROOTS: &[(HKEY, &str)] = &[
        (HKEY_CLASSES_ROOT, r"*\shell"),
        (HKEY_CLASSES_ROOT, r"AllFilesystemObjects\shell"),
        (HKEY_CLASSES_ROOT, r"Directory\shell"),
        (HKEY_CLASSES_ROOT, r"Folder\shell"),
        (HKEY_CURRENT_USER, r"Software\Classes\*\shell"),
        (HKEY_CURRENT_USER, r"Software\Classes\AllFilesystemObjects\shell"),
        (HKEY_CURRENT_USER, r"Software\Classes\Directory\shell"),
        (HKEY_CURRENT_USER, r"Software\Classes\Folder\shell"),
    ];

    struct RegKey(HKEY);

    impl RegKey {
        fn open(parent: HKEY, subkey: &str) -> Option<Self> {
            let wide = crate::winutil::str_to_wide(subkey);
            let mut key = HKEY::default();
            // SAFETY: `wide` is null-terminated and lives across the call.
            unsafe { RegOpenKeyExW(parent, PCWSTR(wide.as_ptr()), Some(0), KEY_READ, &mut key) }
                .ok()
                .ok()?;
            Some(Self(key))
        }

        fn read_string(&self, value_name: Option<&str>) -> Option<String> {
            let name_wide = value_name.map(crate::winutil::str_to_wide);
            let name_ptr = match name_wide.as_ref() {
                Some(w) => PCWSTR(w.as_ptr()),
                None => PCWSTR::null(),
            };
            let mut ty = REG_VALUE_TYPE(0);
            let mut byte_len = 0u32;
            // SAFETY: probing required buffer size with null output pointer.
            let status = unsafe {
                RegQueryValueExW(self.0, name_ptr, None, Some(&mut ty), None, Some(&mut byte_len))
            };
            if status.is_err() || byte_len == 0 || byte_len > MAX_REG_VALUE_BYTES {
                return None;
            }
            if ty != REG_SZ && ty != REG_EXPAND_SZ {
                return None;
            }

            let word_len = (byte_len as usize).div_ceil(2);
            let mut buf = vec![0u16; word_len];
            let mut actual_bytes = (word_len.saturating_mul(2)) as u32;
            // SAFETY: `buf` is properly aligned for UTF-16 and `actual_bytes` matches its byte length.
            let status = unsafe {
                RegQueryValueExW(
                    self.0,
                    name_ptr,
                    None,
                    Some(&mut ty),
                    Some(buf.as_mut_ptr().cast::<u8>()),
                    Some(&mut actual_bytes),
                )
            };
            if status.is_err() || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
                return None;
            }
            let used_words = ((actual_bytes as usize) / 2).min(buf.len());
            let slice = buf.get(..used_words)?;
            let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            let trimmed = String::from_utf16_lossy(slice.get(..end)?);
            let trimmed = trimmed.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }

        fn enum_subkeys(&self, limit: u32) -> Vec<String> {
            let mut out = Vec::new();
            let mut buf = vec![0u16; 256];
            for idx in 0..limit {
                let mut len = buf.len() as u32;
                // SAFETY: `buf` has space for `len` UTF-16 code units.
                let status = unsafe {
                    RegEnumKeyExW(
                        self.0,
                        idx,
                        Some(PWSTR(buf.as_mut_ptr())),
                        &mut len,
                        None,
                        None,
                        None,
                        None,
                    )
                };
                if status == ERROR_MORE_DATA {
                    // Skip unusually long subkey names rather than growing unboundedly.
                    continue;
                }
                if status.is_err() {
                    break;
                }
                let used = (len as usize).min(buf.len());
                if let Some(slice) = buf.get(..used) {
                    out.push(String::from_utf16_lossy(slice));
                }
            }
            out
        }
    }

    impl Drop for RegKey {
        fn drop(&mut self) {
            // SAFETY: `self.0` was opened by `RegOpenKeyExW` and is closed exactly once.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    struct OwnedPidlList(Vec<*mut ITEMIDLIST>);

    impl Drop for OwnedPidlList {
        fn drop(&mut self) {
            for pidl in self.0.drain(..) {
                // SAFETY: each pointer came from `ILCreateFromPathW` and is non-null.
                unsafe { ILFree(Some(pidl.cast_const())) };
            }
        }
    }

    fn guid_from_bytes(b: [u8; 16]) -> GUID {
        let d1 = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        let d2 = u16::from_be_bytes([b[4], b[5]]);
        let d3 = u16::from_be_bytes([b[6], b[7]]);
        let d4 = [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]];
        GUID::from_values(d1, d2, d3, d4)
    }

    fn take_pwstr(ptr: PWSTR) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `ptr` was allocated by COM and must be released with `CoTaskMemFree`.
        let text = unsafe { ptr.to_string() }.ok();
        unsafe { CoTaskMemFree(Some(ptr.0.cast())) };
        text
    }

    pub fn discover_registered_handlers() -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();

        for &(hive, root_path) in ROOTS {
            if out.len() >= MAX_HANDLERS {
                break;
            }
            let Some(root_key) = RegKey::open(hive, root_path) else {
                continue;
            };
            for subname in root_key.enum_subkeys(MAX_SUBKEYS_PER_ROOT) {
                if out.len() >= MAX_HANDLERS {
                    break;
                }
                let Some(subkey) = RegKey::open(root_key.0, &subname) else {
                    continue;
                };
                let Some(clsid) = subkey.read_string(Some("ExplorerCommandHandler")) else {
                    continue;
                };
                if parse_clsid_braced(&clsid).is_none() {
                    continue;
                }
                let normalized = clsid.to_ascii_uppercase();
                if !seen.insert(normalized.clone()) {
                    continue;
                }
                let app_group = subkey
                    .read_string(Some("MUIVerb"))
                    .or_else(|| subkey.read_string(None))
                    .unwrap_or(subname);
                out.push((app_group, normalized));
            }
        }

        out
    }

    fn build_shell_item_array(paths: &[PathBuf]) -> Option<IShellItemArray> {
        let mut pidls = OwnedPidlList(Vec::new());
        for path in paths.iter().take(MAX_QUERY_PATHS) {
            if path.as_os_str().is_empty() {
                continue;
            }
            let wide = crate::winutil::to_wide(path.as_os_str());
            // SAFETY: `wide` is null-terminated; non-null results are owned by `pidls`.
            let pidl = unsafe { ILCreateFromPathW(PCWSTR(wide.as_ptr())) };
            if !pidl.is_null() {
                pidls.0.push(pidl);
            }
        }
        if pidls.0.is_empty() {
            return None;
        }
        let ptrs: Vec<*const ITEMIDLIST> = pidls.0.iter().map(|p| p.cast_const()).collect();
        // SAFETY: all pointers in `ptrs` remain valid for the duration of this call.
        unsafe { SHCreateShellItemArrayFromIDLists(&ptrs) }.ok()
    }

    fn collect_command(
        cmd: &IExplorerCommand,
        items: &IShellItemArray,
        app_group: &str,
        clsid: &str,
        depth: usize,
        budget: &mut usize,
    ) -> Option<ModernMenuItem> {
        if depth > MAX_SUBMENU_DEPTH || *budget == 0 {
            return None;
        }
        // Pass `foktobeslow = false` so slow/remote handlers cannot stall discovery.
        let state = unsafe { cmd.GetState(items, false) }.unwrap_or(0);
        if (state & (ECS_HIDDEN.0 as u32)) != 0 {
            return None;
        }
        let enabled = (state & (ECS_DISABLED.0 as u32)) == 0;
        let title = unsafe { cmd.GetTitle(items) }.ok().and_then(take_pwstr)?;
        let title = title.trim().to_owned();
        if title.is_empty() {
            return None;
        }

        let id = unsafe { cmd.GetCanonicalName() }
            .ok()
            .map(|g| format!("{g:?}"))
            .unwrap_or_else(|| format!("{clsid}:{depth}:{budget}"));

        *budget = budget.saturating_sub(1);

        let mut children = Vec::new();
        if depth < MAX_SUBMENU_DEPTH
            && let Ok(sub_enum) = unsafe { cmd.EnumSubCommands() }
        {
            for _ in 0..MAX_SUBCOMMANDS {
                if *budget == 0 {
                    break;
                }
                let mut slot: [Option<IExplorerCommand>; 1] = [None];
                let mut fetched = 0u32;
                let hr = unsafe { sub_enum.Next(&mut slot, Some(&mut fetched)) };
                if hr != S_OK || fetched == 0 {
                    break;
                }
                if let Some(child_cmd) = slot[0].take()
                    && let Some(child) =
                        collect_command(&child_cmd, items, app_group, clsid, depth + 1, budget)
                {
                    children.push(child);
                }
            }
        }

        Some(ModernMenuItem {
            id,
            title,
            app_group: app_group.to_owned(),
            clsid: clsid.to_owned(),
            enabled,
            children,
        })
    }

    pub fn query_modern_menu(paths: &[PathBuf]) -> Vec<ModernMenuGroup> {
        if paths.is_empty() {
            return Vec::new();
        }
        let _com = crate::winutil::ComGuard::sta();
        let Some(item_array) = build_shell_item_array(paths) else {
            return Vec::new();
        };

        let handlers = discover_registered_handlers();
        let mut collected = Vec::new();
        let mut budget = MAX_TOTAL_ITEMS;

        for (app_group, clsid) in handlers {
            if budget == 0 {
                break;
            }
            let Some(bytes) = parse_clsid_braced(&clsid) else {
                continue;
            };
            let guid = guid_from_bytes(bytes);
            // SAFETY: COM is initialized on this thread (or already initialized in caller's mode).
            let Ok(cmd) = (unsafe {
                CoCreateInstance::<_, IExplorerCommand>(
                    &guid,
                    None,
                    CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER,
                )
            }) else {
                continue;
            };
            if let Some(item) =
                collect_command(&cmd, &item_array, &app_group, &clsid, 0, &mut budget)
            {
                collected.push(item);
            }
        }

        group_modern_items(collected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_item(app_group: &str, title: &str, clsid: &str, enabled: bool) -> ModernMenuItem {
        ModernMenuItem {
            id: format!("{app_group}:{title}"),
            title: title.to_owned(),
            app_group: app_group.to_owned(),
            clsid: clsid.to_owned(),
            enabled,
            children: Vec::new(),
        }
    }

    #[test]
    fn groups_preserve_insertion_order() {
        let items = vec![
            make_item("ZApp", "First Z", "{00000001-0000-0000-0000-000000000001}", true),
            make_item("AApp", "First A", "{00000002-0000-0000-0000-000000000002}", true),
            make_item("ZApp", "Second Z", "{00000003-0000-0000-0000-000000000003}", true),
            make_item("MApp", "Only M", "{00000004-0000-0000-0000-000000000004}", true),
        ];

        let groups = group_modern_items(items);
        let names: Vec<&str> = groups.iter().map(|g| g.app_name.as_str()).collect();
        assert_eq!(names, vec!["ZApp", "AApp", "MApp"]);

        let z_titles: Vec<&str> = groups[0].items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(z_titles, vec!["First Z", "Second Z"]);
    }

    #[test]
    fn deduplicates_within_same_app_group_only() {
        let items = vec![
            make_item("AppA", "Share", "{00000001-0000-0000-0000-000000000001}", true),
            make_item("AppA", "Share", "{00000002-0000-0000-0000-000000000002}", true),
            make_item("AppA", "  Share  ", "{00000003-0000-0000-0000-000000000003}", true),
            make_item("AppB", "Share", "{00000004-0000-0000-0000-000000000004}", true),
        ];

        let groups = group_modern_items(items);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].items.len(), 1);
        assert_eq!(groups[0].items[0].clsid, "{00000001-0000-0000-0000-000000000001}");
        assert_eq!(groups[1].app_name, "AppB");
        assert_eq!(groups[1].items.len(), 1);
    }

    #[test]
    fn filters_disabled_and_empty_titles() {
        let items = vec![
            make_item("AppA", "", "{00000001-0000-0000-0000-000000000001}", true),
            make_item("AppA", "   \t\n ", "{00000002-0000-0000-0000-000000000002}", true),
            make_item("AppA", "Disabled Item", "{00000003-0000-0000-0000-000000000003}", false),
            make_item("AppB", "Only Disabled", "{00000004-0000-0000-0000-000000000004}", false),
            make_item("AppA", "Valid", "{00000005-0000-0000-0000-000000000005}", true),
        ];

        let groups = group_modern_items(items);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].app_name, "AppA");
        assert_eq!(groups[0].items.len(), 1);
        assert_eq!(groups[0].items[0].title, "Valid");
    }

    #[test]
    fn parse_clsid_braced_valid() {
        let lower = parse_clsid_braced("{01020304-0506-0708-090a-0b0c0d0e0f10}");
        let upper = parse_clsid_braced("{01020304-0506-0708-090A-0B0C0D0E0F10}");
        let expected = [
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
            0x0f, 0x10,
        ];
        assert_eq!(lower, Some(expected));
        assert_eq!(upper, Some(expected));
    }

    #[test]
    fn parse_clsid_braced_rejects_malformed() {
        let cases = [
            "",
            "01020304-0506-0708-090a-0b0c0d0e0f10",
            "{01020304-0506-0708-090a-0b0c0d0e0f10",
            "01020304-0506-0708-090a-0b0c0d0e0f10}",
            "{010203040506-0708-090a-0b0c0d0e0f10}",
            "{01020304-0506-0708-090g-0b0c0d0e0f10}",
            "{01020304-0506-0708-090a-0b0c0d0e0f1}",
            "{01020304-0506-0708-090a-0b0c0d0e0f100}",
            "{01020304_0506_0708_090a_0b0c0d0e0f10}",
            "{ё1020304-0506-0708-090a-0b0c0d0e0f10}",
        ];
        for bad in cases {
            assert_eq!(parse_clsid_braced(bad), None, "expected None for {bad:?}");
        }
    }
}
