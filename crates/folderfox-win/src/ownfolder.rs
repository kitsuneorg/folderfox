//! Ensures FolderFox does not keep its own installation folder as the process's
//! current working directory, so installers and auto-updaters can cleanly
//! rename/replace the install directory while FolderFox (or child processes it
//! spawned) is running.

use std::path::Path;

/// Moves the process working directory away from the executable's folder if
/// they currently match (or if cwd is inside the install directory).
pub fn leave() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(exe_dir) = exe.parent() else {
        return;
    };
    let Ok(cwd) = std::env::current_dir() else {
        return;
    };
    if is_inside(&cwd, exe_dir) {
        let target = std::env::var_os("USERPROFILE")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let _ = std::env::set_current_dir(target);
    }
}

fn is_inside(path: &Path, dir: &Path) -> bool {
    let a = path.to_string_lossy().to_ascii_lowercase();
    let b = dir.to_string_lossy().to_ascii_lowercase();
    let a = a.trim_end_matches('\\');
    let b = b.trim_end_matches('\\');
    a == b || a.starts_with(&format!("{b}\\"))
}
