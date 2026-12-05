//! Guards for destructive steps: which folders may be installed into, uninstalled,
//! cleaned and which processes may be stopped. Pure string logic (Windows paths),
//! so it is unit-tested on any system.

use std::path::Path;

use crate::plan::{MAIN_EXE, SETUP_EXE};

/// The only images the installer ever stops, as `<install dir>\<name>`.
#[cfg_attr(not(windows), allow(dead_code))]
pub const PROCESS_NAMES: [&str; 3] = [MAIN_EXE, "folderfox-look.exe", "folderfox-preview-worker.exe"];

/// Folders of the running system that must never be an install target.
#[derive(Clone, Debug, Default)]
pub struct SafeEnv {
    pub user_profile: Option<String>,
    pub system_root: Option<String>,
    /// `%ProgramFiles%`, `%ProgramFiles(x86)%`, `%ProgramW6432%`.
    pub program_files: Vec<String>,
    pub local_appdata: Option<String>,
    pub app_data: Option<String>,
    pub program_data: Option<String>,
}

impl SafeEnv {
    pub fn from_process() -> SafeEnv {
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let mut program_files: Vec<String> =
            ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"].iter().filter_map(|k| get(k)).collect();
        program_files.dedup();
        SafeEnv {
            user_profile: get("USERPROFILE"),
            system_root: get("SystemRoot").or_else(|| get("windir")),
            program_files,
            local_appdata: get("LOCALAPPDATA"),
            app_data: get("APPDATA"),
            program_data: get("ProgramData"),
        }
    }
}

/// Lower-cased, backslash-separated form of an absolute local path (`c:\a\b`, a drive root is `c:`).
/// Rejects anything that is not a plain `X:\...` path.
fn normalize(p: &str) -> Result<String, String> {
    let bad = |why: &str| Err(format!("\"{p}\" is not a usable folder: {why}"));
    if p.chars().any(|c| c.is_control() || "\"<>|?*%".contains(c)) {
        return bad("it contains forbidden characters");
    }
    let s = p.replace('/', "\\");
    if s.starts_with("\\\\") {
        return bad("network and device paths are not supported");
    }
    let b = s.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' || (b.len() > 2 && b[2] != b'\\') {
        return bad("it must be an absolute path like C:\\Folder");
    }
    let rest = s[2..].trim_end_matches('\\');
    let mut out = format!("{}:", s[..1].to_lowercase());
    if rest.is_empty() {
        return Ok(out);
    }
    for comp in rest[1..].split('\\') {
        if comp.is_empty() || comp == "." || comp == ".." {
            return bad("it contains empty, \".\" or \"..\" parts");
        }
        if comp.contains(':') || comp.ends_with([' ', '.']) {
            return bad("a part of it ends with a space or dot, or contains a colon");
        }
        out.push('\\');
        out.push_str(&comp.to_lowercase());
    }
    Ok(out)
}

/// `child` lies strictly below `parent` (both normalized).
fn is_under(child: &str, parent: &str) -> bool {
    child.len() > parent.len() && child.starts_with(parent) && child[parent.len()..].starts_with('\\')
}

fn join(base: &str, tail: &str) -> String {
    format!("{base}\\{tail}")
}

/// Checks a folder against the guard list; no file system access.
pub fn check_install_dir_in(dir: &str, env: &SafeEnv) -> Result<(), String> {
    let d = normalize(dir)?;
    if d.len() < 4 {
        return Err(format!("\"{dir}\" is a drive root; pick a folder"));
    }
    let norm = |s: &Option<String>| s.as_deref().and_then(|v| normalize(v).ok());
    let profile = norm(&env.user_profile);
    let sysroot = norm(&env.system_root).unwrap_or_else(|| "c:\\windows".into());
    let local = norm(&env.local_appdata);
    let roaming = norm(&env.app_data);
    let pdata = norm(&env.program_data).unwrap_or_else(|| "c:\\programdata".into());
    let mut pfs: Vec<String> = env.program_files.iter().filter_map(|v| normalize(v).ok()).collect();
    pfs.extend(["c:\\program files".to_string(), "c:\\program files (x86)".to_string()]);

    // Folders that may not be the target themselves.
    let mut exact: Vec<String> = vec!["c:\\users".into(), pdata.clone(), sysroot.clone()];
    exact.extend(pfs.iter().cloned());
    if let Some(p) = &profile {
        exact.push(p.clone());
        for n in ["desktop", "documents", "downloads", "pictures", "music", "videos", "appdata"] {
            exact.push(join(p, n));
        }
        for n in ["appdata\\local", "appdata\\roaming", "appdata\\locallow", "appdata\\local\\programs"] {
            exact.push(join(p, n));
        }
    }
    for base in [&local, &roaming].into_iter().flatten() {
        exact.push(base.clone());
    }
    if let Some(l) = &local {
        exact.push(join(l, "programs"));
    }
    if exact.contains(&d) {
        return Err(format!("\"{dir}\" is a system or profile folder; pick a subfolder (for example {dir}\\FolderFox)"));
    }
    // A folder that contains any of those (C:\Users, ...) is just as bad.
    if exact.iter().any(|a| is_under(a, &d)) {
        return Err(format!("\"{dir}\" contains system or profile folders; pick a subfolder"));
    }
    if d == sysroot || is_under(&d, &sysroot) {
        return Err(format!("\"{dir}\" is inside the Windows folder"));
    }
    Ok(())
}

/// Strips the `\\?\` prefix of a canonical path (local drives only).
#[cfg_attr(not(windows), allow(dead_code))]
fn strip_verbatim(p: &str) -> &str {
    p.strip_prefix("\\\\?\\").filter(|r| !r.starts_with("UNC\\")).unwrap_or(p)
}

/// `Ok` when `dir` may be installed into, uninstalled from, cleaned or searched for processes.
pub fn is_safe_install_dir(dir: &str) -> Result<(), String> {
    let env = SafeEnv::from_process();
    check_install_dir_in(dir, &env)?;
    // Junctions and symlinks: judge the folder it really is.
    #[cfg(windows)]
    if let Ok(real) = std::fs::canonicalize(dir) {
        let real = real.to_string_lossy().into_owned();
        check_install_dir_in(strip_verbatim(&real), &env)?;
    }
    Ok(())
}

/// The folder holds an install of ours.
pub fn has_marker(dir: &Path) -> bool {
    dir.join(MAIN_EXE).is_file() || dir.join(SETUP_EXE).is_file()
}

/// Safe, and `folderfox.exe` or `folderfox-setup.exe` is in it.
pub fn check_uninstall_dir(dir: &str) -> Result<(), String> {
    is_safe_install_dir(dir)?;
    if !has_marker(Path::new(dir)) {
        return Err(format!("\"{dir}\" does not contain a FolderFox install"));
    }
    Ok(())
}

/// All-users installs live strictly under `%ProgramFiles%` (admin-only writable).
pub fn check_all_users_dir_in(dir: &str, env: &SafeEnv) -> Result<(), String> {
    let d = normalize(dir)?;
    let mut pfs: Vec<String> = env.program_files.iter().filter_map(|v| normalize(v).ok()).collect();
    if pfs.is_empty() {
        pfs.push("c:\\program files".into());
    }
    if pfs.iter().any(|pf| is_under(&d, pf)) {
        Ok(())
    } else {
        Err(format!("an all-users install must be inside {}", env.program_files.first().map_or("C:\\Program Files", |s| s)))
    }
}

pub fn check_all_users_dir(dir: &str) -> Result<(), String> {
    check_all_users_dir_in(dir, &SafeEnv::from_process())
}

#[cfg_attr(not(windows), allow(dead_code))]
/// `image` is exactly `<dir>\<one of our exe names>` (case-insensitive, whole path).
pub fn is_folderfox_image(dir: &str, image: &str) -> bool {
    let fix = |s: &str| s.replace('/', "\\").to_lowercase();
    let d = fix(dir);
    let d = d.trim_end_matches('\\');
    let i = fix(image);
    PROCESS_NAMES.iter().any(|n| i == format!("{d}\\{n}"))
}

/// `.stage-<digits>` and nothing else.
pub fn is_stage_dir_name(name: &str) -> bool {
    name.strip_prefix(".stage-").is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> SafeEnv {
        SafeEnv {
            user_profile: Some(r"C:\Users\Bob".into()),
            system_root: Some(r"C:\Windows".into()),
            program_files: vec![r"C:\Program Files".into(), r"C:\Program Files (x86)".into()],
            local_appdata: Some(r"C:\Users\Bob\AppData\Local".into()),
            app_data: Some(r"C:\Users\Bob\AppData\Roaming".into()),
            program_data: Some(r"C:\ProgramData".into()),
        }
    }

    fn ok(d: &str) -> bool {
        check_install_dir_in(d, &env()).is_ok()
    }

    #[test]
    fn accepts_ordinary_folders() {
        assert!(ok(r"C:\Users\Bob\AppData\Local\Programs\FolderFox"));
        assert!(ok(r"C:\Program Files\FolderFox"));
        assert!(ok(r"D:\FolderFox"));
        assert!(ok(r"D:\Apps\FolderFox\"));
        assert!(ok(r"d:/apps/folderfox"));
        assert!(ok(r"C:\Users\Bob\Tools"));
    }

    #[test]
    fn rejects_roots_and_profile_folders() {
        for d in [
            r"C:\", r"C:", r"d:\", r"C:\Users", r"C:\Users\Bob", r"c:\users\bob\", r"C:\Users\Bob\Desktop",
            r"C:\Users\Bob\Documents", r"C:\Users\Bob\Downloads", r"C:\Users\Bob\AppData",
            r"C:\Users\Bob\AppData\Local", r"C:\Users\Bob\AppData\Roaming",
            r"C:\Users\Bob\AppData\Local\Programs", r"C:\Program Files", r"C:\Program Files (x86)",
            r"C:\ProgramData", r"C:\Windows", r"C:\Windows\System32", r"C:\WINDOWS\FolderFox",
        ] {
            assert!(!ok(d), "{d} must be rejected");
        }
    }

    #[test]
    fn rejects_malformed_paths() {
        for d in [
            "", "FolderFox", r"\FolderFox", r"C:FolderFox", r"\\server\share\FolderFox", r"\\?\C:\FolderFox", r"C:\a\..\Windows",
            r"C:\a\.\b", r"C:\a\\b", "C:\\a\"b", r"C:\a%TEMP%", r"C:\Windows \System32", r"C:\a\b.", r"C:\a\b:ads",
            "C:\\a\nb",
        ] {
            assert!(!ok(d), "{d:?} must be rejected");
        }
    }

    #[test]
    fn missing_env_falls_back_to_literals() {
        let e = SafeEnv::default();
        assert!(check_install_dir_in(r"C:\Windows\x", &e).is_err());
        assert!(check_install_dir_in(r"C:\Program Files", &e).is_err());
        assert!(check_install_dir_in(r"C:\Users", &e).is_err());
        assert!(check_install_dir_in(r"D:\FolderFox", &e).is_ok());
    }

    #[test]
    fn all_users_needs_program_files() {
        let e = env();
        assert!(check_all_users_dir_in(r"C:\Program Files\FolderFox", &e).is_ok());
        assert!(check_all_users_dir_in(r"c:\program files (x86)\FolderFox", &e).is_ok());
        assert!(check_all_users_dir_in(r"C:\Program Files", &e).is_err());
        assert!(check_all_users_dir_in(r"C:\Program Files Evil\FolderFox", &e).is_err());
        assert!(check_all_users_dir_in(r"D:\FolderFox", &e).is_err());
        assert!(check_all_users_dir_in(r"C:\Users\Bob\AppData\Local\Programs\FolderFox", &e).is_err());
    }

    #[test]
    fn stops_only_our_exact_images() {
        let d = r"C:\Program Files\FolderFox";
        assert!(is_folderfox_image(d, r"C:\Program Files\FolderFox\folderfox.exe"));
        assert!(is_folderfox_image(r"c:\program files\folderfox\", r"C:\PROGRAM FILES\FOLDERFOX\FolderFox-Look.exe"));
        assert!(is_folderfox_image(d, r"C:\Program Files\FolderFox\folderfox-preview-worker.exe"));
        assert!(!is_folderfox_image(d, r"C:\Program Files\FolderFox\other.exe"));
        assert!(!is_folderfox_image(d, r"C:\Program Files\FolderFox\sub\folderfox.exe"));
        assert!(!is_folderfox_image(d, r"C:\Program Files\FolderFox2\folderfox.exe"));
        assert!(!is_folderfox_image(d, r"C:\Program Files\FolderFox\folderfox-setup.exe"));
        // A drive root must not match every process.
        assert!(!is_folderfox_image(r"C:\", r"C:\Windows\explorer.exe"));
        assert!(!is_folderfox_image(r"C:\", r"C:\chrome.exe"));
    }

    #[test]
    fn stage_names_are_exact() {
        assert!(is_stage_dir_name(".stage-1234"));
        assert!(!is_stage_dir_name(".stage-"));
        assert!(!is_stage_dir_name(".stage-12a"));
        assert!(!is_stage_dir_name(".stage-1 "));
        assert!(!is_stage_dir_name(".stage-notes"));
        assert!(!is_stage_dir_name("stage-1"));
    }

    #[test]
    fn marker_is_required() {
        let d = std::env::temp_dir().join(format!("folderfox-setup-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert!(!has_marker(&d));
        std::fs::write(d.join(SETUP_EXE), "x").unwrap();
        assert!(has_marker(&d));
        let _ = std::fs::remove_dir_all(&d);
    }
}
