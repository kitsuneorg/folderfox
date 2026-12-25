//! FolderFox as the default file manager, and back.
//!
//! Linux: the handler of `inode/directory` (`xdg-mime default`), using
//! `io.github.kitsuneorg.FolderFox.desktop` (also recognizing the legacy
//! `folderfox.desktop`) and writing a local entry when none is installed
//! (AppImage, unpacked tarball).
//! Windows: the default verb of folders and drives in
//! `HKCU\Software\Classes\{Directory,Drive}\shell`, per user, no admin.
//! The previous values are kept in `<config>/FolderFox/default-fm.txt` and
//! put back by `restore`.

use std::path::PathBuf;
#[cfg(not(windows))]
use std::path::Path;
#[cfg(not(windows))]
use std::process::Command;

fn state_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("default-fm.txt"))
}

/// Saved "key=value" lines of the previous defaults.
fn load_saved() -> Vec<(String, String)> {
    let Some(text) = state_file().and_then(|f| std::fs::read_to_string(f).ok()) else { return Vec::new() };
    text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn save(entries: &[(String, String)]) -> Result<(), String> {
    let file = state_file().ok_or("no config dir")?;
    let text: String = entries.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    crate::util::write_bytes_atomic(&file, text.as_bytes(), false).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn hidden(cmd: &mut Command) -> &mut Command {
    cmd
}

/// Output of a short command, `None` when it can't run or fails.
#[cfg(not(windows))]
fn output(cmd: &mut Command) -> Option<String> {
    let out = hidden(cmd).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(not(windows))]
fn run(cmd: &mut Command) -> Result<(), String> {
    let out = hidden(cmd).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Validates `APPIMAGE` like the updater does: children inherit both `APPIMAGE`
/// and `APPDIR` from another AppImage, so trust the image only when the running
/// program lies inside its `APPDIR` mount and the image is a regular full-path
/// file. This also keeps a stale inherited path out of the desktop entry.
#[cfg(not(windows))]
fn own_appimage_from(exe: &Path, image: Option<PathBuf>, mount: Option<PathBuf>) -> Option<PathBuf> {
    let image = image.filter(|p| {
        p.is_absolute() && std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file())
    })?;
    let mount = mount.filter(|p| p.parent().is_some())?;
    let real_mount = std::fs::canonicalize(&mount).ok()?;
    let real_exe = std::fs::canonicalize(exe).ok()?;
    real_exe.starts_with(&real_mount).then_some(image)
}

#[cfg(not(windows))]
const DESKTOP_PREFERRED: &str = "io.github.kitsuneorg.FolderFox.desktop";
#[cfg(not(windows))]
const DESKTOP_LEGACY: &str = "folderfox.desktop";
#[cfg(not(windows))]
const DESKTOP_IDS: [&str; 2] = [DESKTOP_PREFERRED, DESKTOP_LEGACY];

#[cfg(not(windows))]
fn is_default_desktop_id(id: &str) -> bool {
    DESKTOP_IDS.contains(&id)
}

/// On NixOS a packaged binary lives in `<prefix>/libexec/folderfox/folderfox`;
/// its desktop entry must exec the user-facing wrapper `<prefix>/bin/folderfox`.
#[cfg(not(windows))]
fn nix_wrapper_exe(exe: &Path) -> Option<PathBuf> {
    if !exe.ends_with(Path::new("libexec/folderfox/folderfox")) {
        return None;
    }
    let prefix = exe.parent()?.parent()?.parent()?;
    let wrapper = prefix.join("bin").join("folderfox");
    wrapper.is_file().then_some(wrapper)
}

#[cfg(not(windows))]
fn desktop_installed_in(dirs: &[PathBuf], id: &str) -> bool {
    dirs.iter().any(|d| d.join(id).is_file())
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    const MIME: &str = "inode/directory";

    /// The program to put in Exec: the AppImage itself when run from one, or
    /// the NixOS bin wrapper when launched from `<prefix>/libexec/folderfox`.
    fn exe() -> Option<PathBuf> {
        let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let current = std::env::current_exe().ok();
        if let Some(current) = &current
            && let Some(image) = own_appimage_from(current, env("APPIMAGE"), env("APPDIR"))
        {
            return Some(image);
        }
        if let Some(current) = &current
            && let Some(wrapper) = nix_wrapper_exe(current)
        {
            return Some(wrapper);
        }
        current
    }

    fn local_apps() -> Option<PathBuf> {
        dirs::data_dir().map(|d| d.join("applications"))
    }

    /// Standard XDG application dirs: user data dir, system dirs, and `XDG_DATA_DIRS`.
    fn app_dirs() -> Vec<PathBuf> {
        let mut dirs_: Vec<PathBuf> = Vec::new();
        let mut push = |p: PathBuf| {
            if !dirs_.contains(&p) {
                dirs_.push(p);
            }
        };
        if let Some(local) = local_apps() {
            push(local);
        }
        push(PathBuf::from("/usr/local/share/applications"));
        push(PathBuf::from("/usr/share/applications"));
        let sys = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        for d in sys.split(':').filter(|d| !d.is_empty()) {
            push(PathBuf::from(d).join("applications"));
        }
        dirs_
    }

    /// Desktop Entry Exec quoting for executable paths.
    fn quote_exec(exe: &str) -> String {
        if exe.chars().any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '$' | '`' | ';' | '&' | '|' | '<' | '>' | '(' | ')' | '*')) {
            let escaped = exe.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$").replace('`', "\\`");
            format!("\"{escaped}\"")
        } else {
            exe.to_string()
        }
    }

    pub fn is_default() -> bool {
        output(Command::new("xdg-mime").args(["query", "default", MIME]))
            .as_deref()
            .is_some_and(is_default_desktop_id)
    }

    fn write_entry(path: &Path) -> Result<(), String> {
        let exe = exe().ok_or("no exe path")?;
        let exec = quote_exec(&exe.to_string_lossy());
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=FolderFox\nGenericName=File Manager\nExec={exec} %F\nIcon=folderfox\nStartupWMClass=folderfox\nTerminal=false\nCategories=System;FileTools;FileManager;\nMimeType=inode/directory;\n"
        );
        let existing = std::fs::read_to_string(path).ok();
        if existing.as_deref() != Some(&entry) {
            crate::util::write_bytes_atomic(path, entry.as_bytes(), false).map_err(|e| e.to_string())?;
            if let Some(dir) = path.parent() {
                let _ = Command::new("update-desktop-database").arg(dir).output();
            }
        }
        Ok(())
    }

    pub fn set() -> Result<(), String> {
        let dirs_ = app_dirs();
        let preferred_present = desktop_installed_in(&dirs_, DESKTOP_PREFERRED);
        let legacy_present = desktop_installed_in(&dirs_, DESKTOP_LEGACY);
        let local = local_apps().ok_or("no data dir")?;
        let register = if preferred_present {
            // Already installed system-wide/package-wide: refresh only our own local copy.
            let local_file = local.join(DESKTOP_PREFERRED);
            if local_file.is_file() {
                write_entry(&local_file)?;
            }
            DESKTOP_PREFERRED
        } else if legacy_present {
            // An older package shipped only `folderfox.desktop`; register it
            // without creating a duplicate preferred local entry.
            let local_file = local.join(DESKTOP_LEGACY);
            if local_file.is_file() {
                write_entry(&local_file)?;
            }
            DESKTOP_LEGACY
        } else {
            let local_file = local.join(DESKTOP_PREFERRED);
            write_entry(&local_file)?;
            DESKTOP_PREFERRED
        };
        let previous = output(Command::new("xdg-mime").args(["query", "default", MIME])).unwrap_or_default();
        if !is_default_desktop_id(&previous) {
            save(&[(MIME.to_string(), previous)])?;
        }
        run(Command::new("xdg-mime").args(["default", register, MIME]))
            .map_err(|e| if e.is_empty() { "xdg-mime (xdg-utils)".to_string() } else { e })
    }

    pub fn restore() -> Result<(), String> {
        let previous = load_saved().into_iter().find(|(k, _)| k == MIME).map(|(_, v)| v).unwrap_or_default();
        if !previous.is_empty() {
            run(Command::new("xdg-mime").args(["default", &previous, MIME]))?;
        } else {
            // There was no default: drop ours from mimeapps.list.
            let list = dirs::config_dir().ok_or("no config dir")?.join("mimeapps.list");
            if let Ok(text) = std::fs::read_to_string(&list) {
                let ours: Vec<String> = DESKTOP_IDS
                    .iter()
                    .flat_map(|id| [format!("{MIME}={id};"), format!("{MIME}={id}")])
                    .collect();
                let kept: Vec<&str> = text
                    .lines()
                    .filter(|l| {
                        let t = l.trim();
                        !ours.iter().any(|o| t == o)
                            && !DESKTOP_IDS.iter().any(|id| t.starts_with(&format!("{MIME}={id};")))
                    })
                    .collect();
                let out = if kept.is_empty() { String::new() } else { kept.join("\n") + "\n" };
                crate::util::write_bytes_atomic(&list, out.as_bytes(), false).map_err(|e| e.to_string())?;
            }
        }
        let _ = save(&[]);
        Ok(())
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::winutil;

    const VERB: &str = "folderfox";
    const ROOTS: [&str; 2] = ["Directory", "Drive"];

    fn key(root: &str) -> String {
        format!(r"Software\Classes\{root}\shell")
    }

    /// The default value of a key, "" when unset.
    fn default_of(subkey: &str) -> String {
        winutil::reg_get_default_hkcu(subkey).unwrap_or_default()
    }

    pub fn is_default() -> bool {
        ROOTS.iter().all(|r| default_of(&key(r)) == VERB)
    }

    pub fn set() -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let command = format!("\"{}\" \"%1\"", exe.display());
        let mut saved: std::collections::HashMap<String, String> = load_saved().into_iter().collect();
        let mut changed_saved = false;
        for root in ROOTS {
            let shell = key(root);
            let previous = default_of(&shell);
            if previous != VERB && !saved.contains_key(root) {
                saved.insert(root.to_string(), previous);
                changed_saved = true;
            }
            let verb = format!(r"{shell}\{VERB}");
            winutil::reg_set_default_hkcu(&verb, "FolderFox")?;
            winutil::reg_set_default_hkcu(&format!(r"{verb}\command"), &command)?;
            winutil::reg_set_default_hkcu(&shell, VERB)?;
        }
        if changed_saved {
            let entries: Vec<(String, String)> = saved.into_iter().collect();
            save(&entries)?;
        }
        winutil::notify_shell_assoc_changed();
        Ok(())
    }

    pub fn restore() -> Result<(), String> {
        let saved: std::collections::HashMap<String, String> = load_saved().into_iter().collect();
        for root in ROOTS {
            let shell = key(root);
            let previous = saved.get(root).cloned().unwrap_or_default();
            if previous.is_empty() {
                winutil::reg_delete_default_hkcu(&shell)?;
            } else {
                winutil::reg_set_default_hkcu(&shell, &previous)?;
            }
            winutil::reg_delete_tree_hkcu(&format!(r"{shell}\{VERB}"))?;
        }
        let _ = save(&[]);
        winutil::notify_shell_assoc_changed();
        Ok(())
    }
}

/// Whether folders open in FolderFox now. Runs a command: call off the UI thread.
pub fn is_default() -> bool {
    imp::is_default()
}

/// Makes FolderFox the default; the previous handler is remembered.
pub fn set() -> Result<(), String> {
    imp::set()
}

/// Puts the previous default back.
pub fn restore() -> Result<(), String> {
    imp::restore()
}

/// Whether the "Open in FolderFox" Explorer context-menu entry is installed (Windows HKCU).
pub fn is_open_in_menu() -> bool {
    #[cfg(windows)]
    {
        crate::winutil::reg_get_default_hkcu(r"Software\Classes\Directory\shell\OpenInFolderFox\command")
            .is_some_and(|s| !s.is_empty())
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Installs or removes the "Open in FolderFox" item in Windows Explorer folder/drive context menus.
pub fn set_open_in_menu(enable: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        let keys = [
            (r"Software\Classes\Directory\shell\OpenInFolderFox", "%1"),
            (r"Software\Classes\Directory\Background\shell\OpenInFolderFox", "%V"),
            (r"Software\Classes\Drive\shell\OpenInFolderFox", "%1"),
        ];
        if enable {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let exe_s = exe.display().to_string();
            for (sub, arg) in keys {
                crate::winutil::reg_set_default_hkcu(sub, crate::i18n::tr("Открыть в FolderFox"))?;
                crate::winutil::reg_set_default_hkcu(&format!(r"{sub}\command"), &format!("\"{exe_s}\" \"{arg}\""))?;
            }
        } else {
            for (sub, _) in keys {
                let _ = crate::winutil::reg_delete_tree_hkcu(sub);
            }
        }
        crate::winutil::notify_shell_assoc_changed();
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = enable;
        Ok(())
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::{desktop_installed_in, is_default_desktop_id, nix_wrapper_exe, own_appimage_from};
    use std::path::PathBuf;

    #[test]
    fn desktop_entry_uses_appimage_only_from_its_own_mount() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let (mount, other) = (base.join("mount"), base.join("other"));
        let exe = mount.join("usr/bin/folderfox");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(&exe, b"EXE").unwrap();
        let image = base.join("folderfox.AppImage");
        std::fs::write(&image, b"IMAGE").unwrap();
        let from = |image: Option<PathBuf>, mount: Option<PathBuf>| {
            own_appimage_from(&exe, image, mount)
        };
        assert_eq!(from(Some(image.clone()), Some(mount.clone())), Some(image.clone()));
        assert_eq!(from(Some(image.clone()), Some(other)), None);
        assert_eq!(from(Some(image.clone()), Some(PathBuf::from("/"))), None);
        assert_eq!(from(Some(image.clone()), None), None);
        assert_eq!(from(None, Some(mount)), None);
    }

    #[test]
    fn recognizes_preferred_and_legacy_desktop_ids() {
        assert!(is_default_desktop_id("io.github.kitsuneorg.FolderFox.desktop"));
        assert!(is_default_desktop_id("folderfox.desktop"));
        assert!(!is_default_desktop_id("io.github.kitsuneorg.FolderFox"));
        assert!(!is_default_desktop_id("org.gnome.Nautilus.desktop"));
        assert!(!is_default_desktop_id(""));
    }

    #[test]
    fn detects_installed_desktop_files_in_xdg_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("applications");
        std::fs::create_dir_all(&apps).unwrap();
        let dirs_ = vec![apps.clone()];
        assert!(!desktop_installed_in(&dirs_, "io.github.kitsuneorg.FolderFox.desktop"));
        assert!(!desktop_installed_in(&dirs_, "folderfox.desktop"));
        std::fs::write(apps.join("folderfox.desktop"), b"[Desktop Entry]").unwrap();
        assert!(desktop_installed_in(&dirs_, "folderfox.desktop"));
        assert!(!desktop_installed_in(&dirs_, "io.github.kitsuneorg.FolderFox.desktop"));
        std::fs::write(apps.join("io.github.kitsuneorg.FolderFox.desktop"), b"[Desktop Entry]").unwrap();
        assert!(desktop_installed_in(&dirs_, "io.github.kitsuneorg.FolderFox.desktop"));
    }

    #[test]
    fn nix_libexec_binary_resolves_to_bin_wrapper() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = std::fs::canonicalize(dir.path()).unwrap();
        let real_exe = prefix.join("libexec/folderfox/folderfox");
        std::fs::create_dir_all(real_exe.parent().unwrap()).unwrap();
        std::fs::write(&real_exe, b"EXE").unwrap();
        assert_eq!(nix_wrapper_exe(&real_exe), None);
        let wrapper = prefix.join("bin/folderfox");
        std::fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
        std::fs::write(&wrapper, b"WRAPPER").unwrap();
        assert_eq!(nix_wrapper_exe(&real_exe), Some(wrapper.clone()));
        assert_eq!(nix_wrapper_exe(&wrapper), None);
        let unrelated = prefix.join("libexec/folderfox/other");
        assert_eq!(nix_wrapper_exe(&unrelated), None);
    }
}
