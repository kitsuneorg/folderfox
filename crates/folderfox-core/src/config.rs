//! Resilient configuration loading, corruption backup and portable mode detection.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn unreadable_set() -> &'static Mutex<HashSet<PathBuf>> {
    static SET: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Records that `path` exists but could not be read (AV lock, permissions,
/// invalid UTF-8). Writers must not overwrite it: the in-memory state came
/// from defaults, not from the user's file.
pub fn mark_unreadable(path: &Path) {
    if let Ok(mut g) = unreadable_set().lock() {
        g.insert(path.to_path_buf());
    }
}

/// True if a previous load of `path` failed with a read error (see [`mark_unreadable`]).
pub fn is_unreadable(path: &Path) -> bool {
    unreadable_set().lock().is_ok_and(|g| g.contains(path))
}

/// Clears the unreadable mark (the file was read successfully or replaced by the user).
pub fn clear_unreadable(path: &Path) {
    if let Ok(mut g) = unreadable_set().lock() {
        g.remove(path);
    }
}

/// Renames an unreadable config file to `<name>.corrupt-<unix_ms>` so a later
/// save never silently destroys user data. Best effort.
pub fn backup_corrupt(path: &Path) -> Option<PathBuf> {
    if !path.is_file() {
        return None;
    }
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut name = path.file_name()?.to_os_string();
    name.push(format!(".corrupt-{ms}"));
    let dst = path.with_file_name(name);
    std::fs::rename(path, &dst).ok()?;
    Some(dst)
}

/// Reads a small config file as UTF-8, retrying briefly on transient sharing
/// violations (antivirus or cloud sync clients briefly holding the file).
pub fn read_config_retry(path: &Path) -> std::io::Result<String> {
    let mut last = None;
    for attempt in 0..3u32 {
        match std::fs::read_to_string(path) {
            Ok(s) => return Ok(s),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
                ) =>
            {
                return Err(e);
            }
            Err(e) => {
                last = Some(e);
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(80));
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("config read failed")))
}

/// Reads and deserializes a JSON config file.
///
/// - Missing file: `T::default()`.
/// - Existing but empty/whitespace-only or unparsable: moved aside via
///   [`backup_corrupt`], then `T::default()`.
/// - Other read errors (sharing violation, permissions, invalid UTF-8): the
///   path is recorded with [`mark_unreadable`] so a later save cannot
///   overwrite the user's file with defaults; returns `T::default()`.
pub fn load_json_resilient<T>(path: &Path) -> T
where
    T: serde::de::DeserializeOwned + Default,
{
    let text = match read_config_retry(path) {
        Ok(t) => {
            clear_unreadable(path);
            t
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return T::default(),
        Err(_) => {
            mark_unreadable(path);
            return T::default();
        }
    };
    if text.trim().is_empty() {
        backup_corrupt(path);
        return T::default();
    }
    match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => {
            backup_corrupt(path);
            T::default()
        }
    }
}

/// Resolves the config directory, honoring:
/// 1. `FOLDERFOX_CONFIG_DIR` environment override
/// 2. Portable mode: a `portable` file or `folderfox-portable` folder or `general.json`
///    living next to `exe_dir`
/// 3. Standard platform config directory (`default_dir`)
pub fn resolve_config_dir(
    env_override: Option<&Path>,
    exe_dir: Option<&Path>,
    default_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(env) = env_override.filter(|p| !p.as_os_str().is_empty()) {
        return Some(env.to_path_buf());
    }
    if let Some(dir) = exe_dir {
        if dir.join("portable").exists()
            || dir.join("portable.txt").exists()
            || dir.join("general.json").is_file()
        {
            return Some(dir.join("config"));
        }
        let portable_dir = dir.join("folderfox-config");
        if portable_dir.is_dir() {
            return Some(portable_dir);
        }
    }
    default_dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_corrupt_renames_bad_json() {
        let dir = std::env::temp_dir().join(format!("folderfox-cfg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("broken.json");
        std::fs::write(&file, "{not valid json").unwrap();

        #[derive(Default, serde::Deserialize, PartialEq, Debug)]
        struct Dummy {
            x: i32,
        }
        let loaded: Dummy = load_json_resilient(&file);
        assert_eq!(loaded, Dummy::default());
        assert!(!file.exists(), "original broken file should be moved aside");
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("broken.json.corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn portable_detection_honors_env_and_marker() {
        let dir = std::env::temp_dir().join(format!("folderfox-port-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("portable"), b"").unwrap();

        let p = resolve_config_dir(None, Some(&dir), Some(PathBuf::from("/default")));
        assert_eq!(p, Some(dir.join("config")));

        let env_p = resolve_config_dir(
            Some(Path::new("/custom")),
            Some(&dir),
            Some(PathBuf::from("/default")),
        );
        assert_eq!(env_p, Some(PathBuf::from("/custom")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Default, serde::Deserialize, PartialEq, Debug)]
    struct Dummy2 {
        #[serde(default)]
        x: i32,
    }

    #[test]
    fn empty_file_is_backed_up_not_silently_defaulted() {
        let dir = std::env::temp_dir().join(format!("folderfox-cfg-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("empty.json");
        std::fs::write(&file, "  \n").unwrap();
        let v: Dummy2 = load_json_resilient(&file);
        assert_eq!(v, Dummy2::default());
        assert!(!file.exists());
        assert_eq!(
            std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("empty.json.corrupt-"))
                .count(),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_file_is_marked_and_left_alone() {
        let dir = std::env::temp_dir().join(format!("folderfox-cfg-unread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("bad-utf8.json");
        std::fs::write(&file, [0xff, 0xfe, 0x00, 0x80]).unwrap();
        let v: Dummy2 = load_json_resilient(&file);
        assert_eq!(v, Dummy2::default());
        assert!(is_unreadable(&file));
        assert!(file.exists(), "unreadable file must not be moved or replaced");
        clear_unreadable(&file);
        assert!(!is_unreadable(&file));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-cfg-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_and_valid_files_do_not_create_backups_or_marks() {
        let dir = temp_dir("valid");
        let missing = dir.join("missing.json");
        let v: Dummy2 = load_json_resilient(&missing);
        assert_eq!(v, Dummy2::default());
        assert!(!is_unreadable(&missing));
        assert!(!missing.exists());
        assert_eq!(backup_corrupt(&missing), None);
        assert_eq!(backup_corrupt(&dir), None, "directories are not backed up");

        let valid = dir.join("valid.json");
        std::fs::write(&valid, r#"{"x": 42}"#).unwrap();
        mark_unreadable(&valid);
        let v: Dummy2 = load_json_resilient(&valid);
        assert_eq!(v.x, 42);
        assert!(valid.exists());
        assert!(!is_unreadable(&valid), "a successful load clears the unreadable mark");
        assert_eq!(std::fs::read_dir(&dir).unwrap().flatten().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_corrupt_moves_file_verbatim_and_returns_destination() {
        let dir = temp_dir("backup");
        let file = dir.join("broken.json");
        let bytes = b"{\"x\":1";
        std::fs::write(&file, bytes).unwrap();
        let dst = backup_corrupt(&file).unwrap();
        assert!(!file.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), bytes);
        let name = dst.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("broken.json.corrupt-"), "{name}");
        assert_eq!(backup_corrupt(&file), None, "second backup has nothing to move");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_config_retry_returns_immediately_on_missing_and_invalid_utf8() {
        let dir = temp_dir("retry");
        let missing = dir.join("missing.json");
        assert_eq!(read_config_retry(&missing).unwrap_err().kind(), std::io::ErrorKind::NotFound);

        let bad = dir.join("bad.json");
        std::fs::write(&bad, [0xff, 0xfe]).unwrap();
        assert_eq!(read_config_retry(&bad).unwrap_err().kind(), std::io::ErrorKind::InvalidData);

        let good = dir.join("good.json");
        std::fs::write(&good, "  ok\n").unwrap();
        assert_eq!(read_config_retry(&good).unwrap(), "  ok\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn portable_detection_checks_all_markers_and_ignores_empty_override() {
        let dir = temp_dir("portable-cases");
        let default = PathBuf::from("/default");
        let plain = dir.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(resolve_config_dir(None, Some(&plain), Some(default.clone())), Some(default.clone()));
        assert_eq!(
            resolve_config_dir(Some(Path::new("")), Some(&plain), Some(default.clone())),
            Some(default.clone())
        );
        assert_eq!(resolve_config_dir(None, None, None), None);

        let config_dir = dir.join("with-dir");
        std::fs::create_dir_all(config_dir.join("folderfox-config")).unwrap();
        assert_eq!(
            resolve_config_dir(None, Some(&config_dir), None),
            Some(config_dir.join("folderfox-config"))
        );

        let marker_txt = dir.join("marker-txt");
        std::fs::create_dir_all(&marker_txt).unwrap();
        std::fs::write(marker_txt.join("portable.txt"), "").unwrap();
        assert_eq!(
            resolve_config_dir(None, Some(&marker_txt), Some(default.clone())),
            Some(marker_txt.join("config"))
        );

        let general = dir.join("general");
        std::fs::create_dir_all(&general).unwrap();
        std::fs::write(general.join("general.json"), "{}").unwrap();
        assert_eq!(resolve_config_dir(None, Some(&general), Some(default.clone())), Some(general.join("config")));
        assert_eq!(
            resolve_config_dir(Some(Path::new("/custom")), Some(&general), Some(default.clone())),
            Some(PathBuf::from("/custom"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
