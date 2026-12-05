//! What an install writes: files, registry values, shortcuts. Built as plain
//! data (Windows-style strings) so every mode is unit-tested on any system.

use crate::options::{Options, join_win};

/// FolderFox's uninstall entry id.
pub const APP_ID: &str = "{69730642-767D-4BF8-A0C4-C2378159719E}";
pub const UNINSTALL_PARENT: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
pub const PUBLISHER: &str = "FolderFox developers";
pub const HOME_URL: &str = "https://github.com/kitsuneorg/folderfox";
/// The installer copy kept in the install folder; it is the uninstaller.
pub const SETUP_EXE: &str = "folderfox-setup.exe";
pub const MAIN_EXE: &str = "folderfox.exe";
pub const MPV_FILES: [&str; 2] = ["libmpv-2.dll", "libmpv-README.txt"];

/// Every file a release can put into the folder (the uninstaller removes
/// these and the folder only when it is empty afterwards).
pub const KNOWN_FILES: [&str; 11] = [
    "folderfox.exe",
    "folderfox-look.exe",
    "folderfox-preview-worker.exe",
    "folderfox_dialog.dll",
    "README.md",
    "LICENSE",
    "CHANGELOG.md",
    "CHANGELOG.ru.md",
    "libmpv-2.dll",
    "libmpv-README.txt",
    SETUP_EXE,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hive {
    CurrentUser,
    LocalMachine,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegData {
    Str(String),
    Dword(u32),
}

/// One value; `name` empty = the key's default value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegWrite {
    pub key: String,
    pub name: String,
    pub data: RegData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkFolder {
    Programs,
    Desktop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub folder: LinkFolder,
    pub file_name: String,
    pub target: String,
    pub work_dir: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub hive: Hive,
    pub dir: String,
    /// File names (flat) taken from the payload, `libmpv` ones only when chosen.
    pub files: Vec<String>,
    pub registry: Vec<RegWrite>,
    pub shortcuts: Vec<Shortcut>,
    /// Run `folderfox --set-default` as the original user afterwards.
    pub set_default: bool,
}

pub fn uninstall_key() -> String {
    format!(r"{UNINSTALL_PARENT}\{APP_ID}")
}

/// The key the old Inno installer wrote.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn inno_key() -> String {
    format!(r"{UNINSTALL_PARENT}\{APP_ID}_is1")
}

pub fn hive_of(all_users: bool) -> Hive {
    if all_users { Hive::LocalMachine } else { Hive::CurrentUser }
}

/// Explorer menu keys (under `Software\Classes`) with the argument the verb passes.
/// "OpenInFolderFox" is not "folderfox": that verb belongs to the default-file-manager switch.
pub const OPEN_IN_KEYS: [(&str, &str); 3] = [
    (r"Software\Classes\Directory\shell\OpenInFolderFox", "%1"),
    (r"Software\Classes\Directory\Background\shell\OpenInFolderFox", "%V"),
    (r"Software\Classes\Drive\shell\OpenInFolderFox", "%1"),
];

pub fn is_mpv(name: &str) -> bool {
    MPV_FILES.iter().any(|m| m.eq_ignore_ascii_case(name))
}

/// Whether the payload carries the optional player.
pub fn payload_has_mpv(names: &[String]) -> bool {
    names.iter().any(|n| is_mpv(n))
}

pub fn build_plan(opts: &Options, payload: &[(String, u64)], version: &str, menu_label: &str) -> Plan {
    let dir = opts.dir.trim_end_matches(['\\', '/']).to_string();
    let exe = join_win(&dir, MAIN_EXE);
    let setup = join_win(&dir, SETUP_EXE);
    let files: Vec<String> =
        payload.iter().map(|(n, _)| n.clone()).filter(|n| opts.libmpv || !is_mpv(n)).collect();
    let bytes: u64 = payload.iter().filter(|(n, _)| opts.libmpv || !is_mpv(n)).map(|(_, s)| *s).sum();
    let size_kb = (bytes / 1024) as u32;

    let sw = |key: &str, name: &str, v: &str| RegWrite {
        key: key.to_string(),
        name: name.to_string(),
        data: RegData::Str(v.to_string()),
    };
    let ukey = uninstall_key();
    let all = if opts.all_users { " --all-users" } else { "" };
    let mut registry = vec![
        sw(&ukey, "DisplayName", "FolderFox"),
        sw(&ukey, "DisplayVersion", version),
        sw(&ukey, "Publisher", PUBLISHER),
        sw(&ukey, "DisplayIcon", &exe),
        sw(&ukey, "InstallLocation", &dir),
        sw(&ukey, "URLInfoAbout", HOME_URL),
        sw(&ukey, "HelpLink", &format!("{HOME_URL}/issues")),
        sw(&ukey, "UninstallString", &format!("\"{setup}\" --uninstall{all}")),
        sw(&ukey, "QuietUninstallString", &format!("\"{setup}\" --uninstall --silent{all}")),
        RegWrite { key: ukey.clone(), name: "EstimatedSize".into(), data: RegData::Dword(size_kb) },
        RegWrite { key: ukey.clone(), name: "NoModify".into(), data: RegData::Dword(1) },
        RegWrite { key: ukey, name: "NoRepair".into(), data: RegData::Dword(1) },
    ];
    if opts.open_in {
        for (key, arg) in OPEN_IN_KEYS {
            registry.push(sw(key, "", menu_label));
            registry.push(sw(key, "Icon", &exe));
            registry.push(sw(&format!(r"{key}\command"), "", &format!("\"{exe}\" \"{arg}\"")));
        }
    }

    let link = |folder| Shortcut {
        folder,
        file_name: "FolderFox.lnk".into(),
        target: exe.clone(),
        work_dir: dir.clone(),
    };
    let mut shortcuts = Vec::new();
    if opts.start_menu {
        shortcuts.push(link(LinkFolder::Programs));
    }
    if opts.desktop {
        shortcuts.push(link(LinkFolder::Desktop));
    }
    Plan {
        hive: hive_of(opts.all_users),
        dir,
        files,
        registry,
        shortcuts,
        set_default: opts.default_fm,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::Env;

    fn payload() -> Vec<(String, u64)> {
        ["folderfox.exe", "folderfox-look.exe", "README.md", "libmpv-2.dll", "libmpv-README.txt"]
            .iter()
            .map(|n| (n.to_string(), 2048))
            .collect()
    }

    fn opts() -> Options {
        Options::defaults(&Env { local_appdata: Some(r"C:\U\L".into()), program_files: Some(r"C:\PF".into()) })
    }

    fn value<'a>(p: &'a Plan, key: &str, name: &str) -> Option<&'a RegData> {
        p.registry.iter().find(|w| w.key == key && w.name == name).map(|w| &w.data)
    }

    #[test]
    fn per_user_defaults() {
        let p = build_plan(&opts(), &payload(), "1.0.0", "Open in FolderFox");
        assert_eq!(p.hive, Hive::CurrentUser);
        assert_eq!(p.files, ["folderfox.exe", "folderfox-look.exe", "README.md"]);
        assert_eq!(p.shortcuts.len(), 1);
        assert_eq!(p.shortcuts[0].folder, LinkFolder::Programs);
        assert!(!p.set_default);
        assert!(p.registry.iter().all(|w| w.key.starts_with(UNINSTALL_PARENT)));
        let uk = uninstall_key();
        assert_eq!(
            value(&p, &uk, "UninstallString"),
            Some(&RegData::Str(r#""C:\U\L\Programs\FolderFox\folderfox-setup.exe" --uninstall"#.into()))
        );
        assert_eq!(value(&p, &uk, "EstimatedSize"), Some(&RegData::Dword(6)));
        assert_eq!(value(&p, &uk, "NoModify"), Some(&RegData::Dword(1)));
    }

    #[test]
    fn all_users_uses_hklm_and_tells_the_uninstaller() {
        let mut o = opts();
        o.set_all_users(true, &Env { local_appdata: Some(r"C:\U\L".into()), program_files: Some(r"C:\PF".into()) });
        let p = build_plan(&o, &payload(), "1.0.0", "x");
        assert_eq!(p.hive, Hive::LocalMachine);
        assert_eq!(p.dir, r"C:\PF\FolderFox");
        let q = value(&p, &uninstall_key(), "QuietUninstallString");
        assert_eq!(
            q,
            Some(&RegData::Str(r#""C:\PF\FolderFox\folderfox-setup.exe" --uninstall --silent --all-users"#.into()))
        );
    }

    #[test]
    fn open_in_matches_the_inno_keys() {
        let mut o = opts();
        o.open_in = true;
        let p = build_plan(&o, &payload(), "1.0.0", "Открыть в FolderFox");
        let dir_key = r"Software\Classes\Directory\shell\OpenInFolderFox";
        assert_eq!(value(&p, dir_key, ""), Some(&RegData::Str("Открыть в FolderFox".into())));
        assert_eq!(value(&p, dir_key, "Icon"), Some(&RegData::Str(r"C:\U\L\Programs\FolderFox\folderfox.exe".into())));
        let bg = format!(r"{}\command", r"Software\Classes\Directory\Background\shell\OpenInFolderFox");
        assert_eq!(
            value(&p, &bg, ""),
            Some(&RegData::Str(r#""C:\U\L\Programs\FolderFox\folderfox.exe" "%V""#.into()))
        );
        let drive = format!(r"{}\command", r"Software\Classes\Drive\shell\OpenInFolderFox");
        assert!(matches!(value(&p, &drive, ""), Some(RegData::Str(s)) if s.ends_with(r#""%1""#)));
    }

    #[test]
    fn options_toggle_files_and_shortcuts() {
        let mut o = opts();
        o.libmpv = true;
        o.desktop = true;
        o.start_menu = false;
        o.default_fm = true;
        let p = build_plan(&o, &payload(), "1.0.0", "x");
        assert_eq!(p.files.len(), 5);
        assert_eq!(p.shortcuts.len(), 1);
        assert_eq!(p.shortcuts[0].folder, LinkFolder::Desktop);
        assert!(p.set_default);
    }

    #[test]
    fn keys_and_payload_helpers() {
        assert_eq!(inno_key(), format!("{}_is1", uninstall_key()));
        assert!(payload_has_mpv(&["libmpv-2.dll".to_string()]));
        assert!(!payload_has_mpv(&["folderfox.exe".to_string()]));
        assert!(KNOWN_FILES.contains(&"libmpv-2.dll"));
    }
}
