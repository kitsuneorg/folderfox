//! Snapshot a bounded selection before confirmation and recheck it on the worker.
use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_PLAN_ITEMS: usize = 2_000;
/// Files at least this large are suggested by the "Large files" scanner.
pub const BIG_FILE_MIN: u64 = 50 << 20;
/// How many largest files that scanner returns.
pub const BIG_FILE_LIMIT: usize = 200;
/// Upper bound for the other category scanners, keeping the list light in the UI.
pub const MAX_SCAN_ITEMS: usize = 500;
const MAX_SCAN_DEPTH: usize = 128;

pub struct CleanupItem {
    pub path: PathBuf,
    pub expected_size: u64,
    pub is_dir: bool,
    pub mtime_secs: Option<u64>,
    pub inode: Option<u64>,
}

pub struct CleanupPlan {
    pub root: PathBuf,
    pub items: Vec<CleanupItem>,
    pub total_bytes: u64,
    pub free_before: Option<u64>,
    pub truncated: bool,
    // Directories of the "Empty folders" category must only be removed with
    // remove_dir: a folder that gained files since the scan must survive.
    empty_dirs_only: bool,
    // Preserve subsecond precision for same-size rewrites during confirmation.
    modified: HashMap<PathBuf, Option<SystemTime>>,
    skipped: usize,
}

#[derive(Default)]
pub struct CleanupOutcome {
    pub deleted: usize,
    pub skipped: usize,
    pub freed_bytes: u64,
    pub free_before: Option<u64>,
    pub free_after: Option<u64>,
    pub errors: Vec<String>,
    pub log_path: Option<PathBuf>,
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

// A link in a parent would redirect even symlink_metadata on the leaf.
fn inspect(root: &Path, path: &Path) -> Option<Metadata> {
    let relative = path.strip_prefix(root).ok()?;
    if relative.as_os_str().is_empty() || !relative.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    for parent in path.ancestors().skip(1).take_while(|p| p.starts_with(root)) {
        let meta = fs::symlink_metadata(parent).ok()?;
        if !meta.is_dir() || is_link(&meta) {
            return None;
        }
    }
    let meta = fs::symlink_metadata(path).ok()?;
    (!is_link(&meta) && (meta.is_file() || meta.is_dir())).then_some(meta)
}

#[cfg(unix)]
fn inode(meta: &Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.ino())
}

#[cfg(not(unix))]
fn inode(_: &Metadata) -> Option<u64> {
    None
}

fn seconds(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

pub fn build_plan(root: &Path, paths: &[PathBuf], free_before: Option<u64>) -> CleanupPlan {
    build_plan_with(root, paths, free_before, false)
}

/// Plan for the "Empty folders" cleanup category: directories are removed
/// non-recursively so a folder that became non-empty is never wiped.
pub fn build_empty_plan(root: &Path, paths: &[PathBuf], free_before: Option<u64>) -> CleanupPlan {
    build_plan_with(root, paths, free_before, true)
}

fn build_plan_with(root: &Path, paths: &[PathBuf], free_before: Option<u64>, empty_dirs_only: bool) -> CleanupPlan {
    let mut plan = CleanupPlan {
        root: root.to_owned(),
        items: Vec::new(),
        total_bytes: 0,
        free_before,
        truncated: paths.len() > MAX_PLAN_ITEMS,
        empty_dirs_only,
        modified: HashMap::new(),
        skipped: paths.len(),
    };
    for path in paths.iter().take(MAX_PLAN_ITEMS) {
        let Some(meta) = inspect(root, path) else { continue };
        let modified = meta.modified().ok();
        if plan.modified.insert(path.clone(), modified).is_some() {
            continue;
        }
        // Directory metadata length is not the size of its contents.
        let expected_size = if meta.is_file() { meta.len() } else { 0 };
        plan.items.push(CleanupItem {
            path: path.clone(),
            expected_size,
            is_dir: meta.is_dir(),
            mtime_secs: modified.and_then(seconds),
            inode: inode(&meta),
        });
        plan.total_bytes = plan.total_bytes.saturating_add(expected_size);
        plan.skipped -= 1;
    }
    plan
}

fn unchanged(plan: &CleanupPlan, item: &CleanupItem) -> bool {
    let Some(meta) = inspect(&plan.root, &item.path) else {
        return false;
    };
    let modified = meta.modified().ok();
    meta.is_dir() == item.is_dir
        && inode(&meta) == item.inode
        && (item.is_dir || meta.len() == item.expected_size)
        && modified.and_then(seconds) == item.mtime_secs
        && plan.modified.get(&item.path) == Some(&modified)
}

pub fn execute_plan(
    plan: &CleanupPlan,
    permanent: bool,
    to_trash: impl Fn(&[PathBuf]) -> Result<(), String>,
) -> CleanupOutcome {
    execute(plan, permanent, to_trash, crate::util::config_dir().as_deref())
}

fn execute(
    plan: &CleanupPlan,
    permanent: bool,
    to_trash: impl Fn(&[PathBuf]) -> Result<(), String>,
    config: Option<&Path>,
) -> CleanupOutcome {
    let mut out = CleanupOutcome {
        free_before: plan.free_before,
        skipped: plan.skipped,
        ..Default::default()
    };
    let mut batch = Vec::new();
    let mut removed_dir = false;
    for item in &plan.items {
        let path = &item.path;
        if crate::ops::is_protected_delete_target(path) || !unchanged(plan, item) {
            out.skipped += 1;
            out.errors.push(format!(
                "{}: {}",
                path.display(),
                crate::i18n::tr("Объект изменён, недоступен или защищён")
            ));
            continue;
        }
        if !permanent {
            batch.push(path.clone());
            continue;
        }
        // std's recursive implementation does not traverse directory symlinks.
        // Empty-folder cleanup uses remove_dir only: if files appeared since the
        // scan, the directory is left in place and reported as skipped.
        let result = if item.is_dir {
            if plan.empty_dirs_only {
                fs::remove_dir(path)
            } else {
                fs::remove_dir_all(path)
            }
        } else {
            fs::remove_file(path)
        };
        match result {
            Ok(()) => {
                out.deleted += 1;
                removed_dir |= item.is_dir;
                out.freed_bytes = out.freed_bytes.saturating_add(item.expected_size);
            }
            Err(e) => {
                out.skipped += 1;
                out.errors.push(format!("{}: {e}", path.display()));
            }
        }
    }
    if !batch.is_empty() {
        match to_trash(&batch) {
            Ok(()) => out.deleted = batch.len(),
            Err(e) => {
                // A shell batch can fail after moving some entries.
                out.deleted = batch
                    .iter()
                    .filter(|p| fs::symlink_metadata(p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound))
                    .count();
                out.skipped += batch.len() - out.deleted;
                out.errors.push(e);
            }
        }
    }
    out.free_after = crate::fs::space_of(&plan.root).map(|s| s.0);
    if removed_dir {
        if let Some((before, after)) = out.free_before.zip(out.free_after) {
            out.freed_bytes = after.saturating_sub(before);
        }
    }
    match append_log(config, plan, &out, permanent) {
        Ok(path) => out.log_path = Some(path),
        Err(e) => out.errors.push(format!("cleanup-log.jsonl: {e}")),
    }
    out
}

fn append_log(config: Option<&Path>, plan: &CleanupPlan, out: &CleanupOutcome, permanent: bool) -> io::Result<PathBuf> {
    let dir = config.ok_or(io::ErrorKind::NotFound)?;
    fs::create_dir_all(dir)?;
    let path = dir.join("cleanup-log.jsonl");
    let entry = serde_json::json!({
        "timestamp": seconds(SystemTime::now()),
        "root": plan.root.to_string_lossy(),
        "permanent": permanent,
        "truncated": plan.truncated,
        "deleted": out.deleted,
        "skipped": out.skipped,
        "freed_bytes": out.freed_bytes,
        "free_before": out.free_before,
        "free_after": out.free_after,
    });
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options.open(&path)?.write_all(format!("{entry}\n").as_bytes())?;
    Ok(path)
}

// --------------------------------------------------------------- category scanners

/// Suggested cleanup categories shown as tabs of the disk analyzer.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Category {
    /// Largest files at or above [`BIG_FILE_MIN`].
    Big,
    /// Directories whose whole subtree contains no files, links or entries.
    Empty,
    /// Safe temporary and cache files/folders.
    Junk,
    /// App data/cache folders in the user profile with no installed app match.
    Leftovers,
}

impl Category {
    pub const ALL: [Category; 4] = [Category::Big, Category::Empty, Category::Junk, Category::Leftovers];
}

/// One scan result. Read-only until the user selects it and confirms cleanup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanupEntry {
    pub path: PathBuf,
    pub size: u64,
    pub is_dir: bool,
}

/// Scans `root` for one category off the UI thread. `cancel` stops long walks.
pub fn scan_category(root: &Path, category: Category, cancel: &AtomicBool) -> Vec<CleanupEntry> {
    if cancel.load(Ordering::Relaxed) || is_protected_system_dir(root) {
        return Vec::new();
    }
    let mut out = match category {
        Category::Big => scan_big(root, BIG_FILE_MIN, BIG_FILE_LIMIT, cancel),
        Category::Empty => scan_empty(root, cancel),
        Category::Junk => scan_junk(root, cancel),
        Category::Leftovers => scan_leftovers(root, cancel),
    };
    // Final defensive fence: never offer protected targets or links.
    out.retain(|entry| {
        !crate::ops::is_protected_delete_target(&entry.path)
            && fs::symlink_metadata(&entry.path).is_ok_and(|meta| !is_link(&meta))
    });
    out
}

fn is_vcs_metadata(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), ".git" | ".hg" | ".svn")
}

/// OS directories a cleanup scanner never descends into or suggests.
fn is_protected_system_dir(path: &Path) -> bool {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw.as_ref());
        let norm = stripped.replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
        let parts: Vec<&str> = norm.split('\\').filter(|s| !s.is_empty()).collect();
        if parts.iter().any(|p| matches!(*p, "$recycle.bin" | "system volume information")) {
            return true;
        }
        parts.len() >= 2
            && matches!(
                parts[1],
                "windows" | "program files" | "program files (x86)" | "programdata" | "recovery" | "perflogs" | "boot"
            )
    }
    #[cfg(not(windows))]
    {
        const PROTECTED: &[&str] = &[
            "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/libx32", "/opt", "/proc", "/root",
            "/run", "/sbin", "/srv", "/sys", "/usr", "/var",
        ];
        PROTECTED.iter().any(|p| path.starts_with(p))
    }
}

fn tree_size(root: &Path, cancel: &AtomicBool) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return total;
        }
        if depth > MAX_SCAN_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return total;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if is_link(&meta) {
                continue;
            }
            if meta.is_dir() {
                if !is_protected_system_dir(&path) {
                    stack.push((path, depth + 1));
                }
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn scan_big(root: &Path, min_size: u64, limit: usize, cancel: &AtomicBool) -> Vec<CleanupEntry> {
    let mut found: Vec<(PathBuf, u64)> = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        if depth > MAX_SCAN_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if is_link(&meta) {
                continue;
            }
            if meta.is_dir() {
                if !is_protected_system_dir(&path) {
                    stack.push((path, depth + 1));
                }
            } else if meta.is_file() && meta.len() >= min_size {
                found.push((path, meta.len()));
            }
        }
    }
    found.retain(|(path, _)| !crate::ops::is_protected_delete_target(path));
    found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    found.truncate(limit);
    found
        .into_iter()
        .map(|(path, size)| CleanupEntry { path, size, is_dir: false })
        .collect()
}

fn scan_empty(root: &Path, cancel: &AtomicBool) -> Vec<CleanupEntry> {
    let mut out = Vec::new();
    if root.file_name().and_then(|n| n.to_str()).is_some_and(is_vcs_metadata) {
        return out;
    }
    collect_empty(root, true, 0, cancel, &mut out);
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.truncate(MAX_SCAN_ITEMS);
    out
}

/// Returns whether the whole subtree of `dir` can be removed as empty. Empty
/// subtrees are reported only at their topmost safe directory, so a selected
/// parent never overlaps a selected child.
fn collect_empty(
    dir: &Path,
    is_root: bool,
    depth: usize,
    cancel: &AtomicBool,
    out: &mut Vec<CleanupEntry>,
) -> bool {
    if cancel.load(Ordering::Relaxed) || depth > MAX_SCAN_DEPTH {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else { return false };
    let mut all_empty = true;
    let mut empty_children = Vec::new();
    for entry in entries.flatten() {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            all_empty = false;
            continue;
        };
        if is_link(&meta) {
            all_empty = false;
            continue;
        }
        if meta.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if is_vcs_metadata(name) || is_protected_system_dir(&path) {
                all_empty = false;
                continue;
            }
            if collect_empty(&path, false, depth + 1, cancel, out) {
                empty_children.push(path);
            } else {
                all_empty = false;
            }
        } else {
            all_empty = false;
        }
    }
    let mut report = |path: PathBuf| {
        if out.len() < MAX_SCAN_ITEMS && !crate::ops::is_protected_delete_target(&path) {
            out.push(CleanupEntry { path, size: 0, is_dir: true });
        }
    };
    if all_empty {
        if is_root {
            for path in empty_children {
                report(path);
            }
        }
        // A non-root empty directory is reported by its parent, unless its
        // parent is empty too (then the parent replaces it as the topmost).
        return !is_root;
    }
    for path in empty_children {
        report(path);
    }
    false
}

fn is_excluded_junk_file(lower: &str) -> bool {
    matches!(lower, "thumbs.db" | "desktop.ini")
}

fn is_junk_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if is_excluded_junk_file(&lower) {
        return false;
    }
    if lower == ".ds_store" {
        return true;
    }
    // `.bak` is not junk: users keep real backup files with that suffix.
    matches!(lower.rsplit_once('.').map(|(_, ext)| ext), Some("tmp" | "dmp"))
}

fn is_temp_dir(path: &Path, lower: &str) -> bool {
    if lower != "temp" {
        return false;
    }
    let parent = path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()).map(str::to_ascii_lowercase);
    if matches!(parent.as_deref(), Some("local" | "windows")) {
        return true;
    }
    let Ok(tmp) = fs::canonicalize(std::env::temp_dir()) else { return false };
    fs::canonicalize(path).is_ok_and(|p| p == tmp) && !crate::ops::is_protected_delete_target(path)
}

/// Checks a whole directory-name token sequence: "Opera Software" matches
/// "opera", but "Operations" does not match "opera".
fn component_matches_marker(component: &str, marker: &str) -> bool {
    let tokens = |text: &str| -> Vec<String> {
        text.to_ascii_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect()
    };
    let have = tokens(component);
    let want = tokens(marker);
    !want.is_empty() && have.windows(want.len()).any(|window| window == want.as_slice())
}

fn has_browser_ancestor(path: &Path) -> bool {
    const MARKERS: &[&str] = &[
        "google-chrome", "chromium", "chrome", "msedge", "microsoft-edge", "firefox", "mozilla", "opera", "brave",
        "vivaldi", "yandex", "user data", "profiles", "temporary internet files",
    ];
    path.ancestors()
        .skip(1)
        .filter_map(|p| p.file_name())
        .filter_map(|name| name.to_str())
        .any(|part| MARKERS.iter().any(|marker| component_matches_marker(part, marker)))
}

fn is_cache_dir(path: &Path, lower: &str) -> bool {
    if lower == "__pycache__"
        || matches!(
            lower,
            "code cache" | "gpucache" | "shadercache" | "dawncache" | "dxcache" | "inetcache" | "grshader cache"
        )
    {
        return true;
    }
    if lower == "thumbnails" {
        let parent = path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()).map(str::to_ascii_lowercase);
        if parent.as_deref() == Some(".cache") {
            return true;
        }
    }
    if matches!(lower, "cache" | "cache2" | "service worker") {
        return has_browser_ancestor(path);
    }
    false
}

fn scan_junk(root: &Path, cancel: &AtomicBool) -> Vec<CleanupEntry> {
    let mut out = Vec::new();
    if root.file_name().and_then(|n| n.to_str()).is_some_and(is_vcs_metadata) {
        return out;
    }
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    'walk: while let Some((dir, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        if depth > MAX_SCAN_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            if out.len() >= MAX_SCAN_ITEMS {
                break 'walk;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if is_link(&meta) {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let lower = name.to_ascii_lowercase();
            if meta.is_dir() {
                if is_vcs_metadata(name) || is_protected_system_dir(&path) {
                    continue;
                }
                if is_temp_dir(&path, &lower) || is_cache_dir(&path, &lower) {
                    if crate::ops::is_protected_delete_target(&path) {
                        continue;
                    }
                    let size = tree_size(&path, cancel);
                    if cancel.load(Ordering::Relaxed) {
                        return Vec::new();
                    }
                    out.push(CleanupEntry { path, size, is_dir: true });
                    continue;
                }
                stack.push((path, depth + 1));
            } else if meta.is_file() && is_junk_file(name) && !crate::ops::is_protected_delete_target(&path) {
                out.push(CleanupEntry { path, size: meta.len(), is_dir: false });
            }
        }
    }
    out.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    out.truncate(MAX_SCAN_ITEMS);
    out
}

#[cfg(not(windows))]
fn leftover_bases_from(cache: Option<PathBuf>, _data: Option<PathBuf>) -> Vec<PathBuf> {
    // ~/.local/share (XDG data) is never a leftover base: apps and scripts
    // without a .desktop file keep real user data there, so a missing desktop
    // entry does not make an arbitrary folder junk.
    cache.into_iter().collect()
}

#[cfg(any(windows, test))]
fn windows_leftover_bases(_roaming: Option<PathBuf>, _local: Option<PathBuf>) -> Vec<PathBuf> {
    // %APPDATA% and %LOCALAPPDATA% hold real application settings and data,
    // including portable apps; guessing leftovers there by installed-app name
    // is never safe (the same reason ~/.local/share is excluded on Unix).
    // Only explicit safe cache locations may be scanned.
    Vec::new()
}

#[cfg(windows)]
fn leftover_bases() -> Vec<PathBuf> {
    windows_leftover_bases(dirs::config_dir(), dirs::data_local_dir())
}

#[cfg(not(windows))]
fn leftover_bases() -> Vec<PathBuf> {
    leftover_bases_from(dirs::cache_dir(), dirs::data_dir())
}

fn normalize_app_name(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

fn insert_app_name(names: &mut HashSet<String>, raw: &str) {
    let norm = normalize_app_name(raw);
    if norm.len() >= 3 {
        names.insert(norm);
    }
}

#[cfg(not(windows))]
fn collect_installed_unix(cancel: &AtomicBool) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut dirs = vec![
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
    ];
    if let Some(data) = dirs::data_dir() {
        dirs.push(data.join("applications"));
        dirs.push(data.join("flatpak/exports/share/applications"));
    }
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return names;
            }
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()).is_none_or(|e| !e.eq_ignore_ascii_case("desktop")) {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|n| n.to_str()) {
                insert_app_name(&mut names, stem);
            }
            if let Ok(text) = fs::read_to_string(&path) {
                for line in text.lines() {
                    if let Some(exec) = line.strip_prefix("Exec=") {
                        if let Some(prog) = exec.split_whitespace().next() {
                            let base = prog.trim_matches('"').rsplit('/').next().unwrap_or(prog);
                            insert_app_name(&mut names, base);
                        }
                    } else if let Some(display) = line.strip_prefix("Name=") {
                        insert_app_name(&mut names, display);
                    }
                }
            }
        }
    }
    names
}

#[cfg(windows)]
fn collect_installed_windows(cancel: &AtomicBool) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Some(p) = std::env::var_os(var) {
            dirs.push(PathBuf::from(p));
        }
    }
    if let Some(local) = dirs::data_local_dir() {
        dirs.push(local.join("Programs"));
    }
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return names;
            }
            if let Some(name) = entry.file_name().to_str() {
                insert_app_name(&mut names, name);
            }
        }
    }
    let mut menu_dirs = Vec::new();
    if let Some(appdata) = dirs::config_dir() {
        menu_dirs.push(appdata.join("Microsoft/Windows/Start Menu/Programs"));
    }
    if let Some(program_data) = std::env::var_os("ProgramData") {
        menu_dirs.push(PathBuf::from(program_data).join("Microsoft/Windows/Start Menu/Programs"));
    }
    let mut visited = 0usize;
    while let Some(dir) = menu_dirs.pop() {
        if cancel.load(Ordering::Relaxed) {
            return names;
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            visited += 1;
            if visited > 4_000 {
                break;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if is_link(&meta) {
                continue;
            }
            if meta.is_dir() {
                menu_dirs.push(path);
            } else if let Some(stem) = path.file_stem().and_then(|n| n.to_str()) {
                insert_app_name(&mut names, stem);
            }
        }
    }
    names
}

fn installed_app_names(cancel: &AtomicBool) -> HashSet<String> {
    #[cfg(windows)]
    {
        collect_installed_windows(cancel)
    }
    #[cfg(not(windows))]
    {
        collect_installed_unix(cancel)
    }
}

fn is_leftover_skipped_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "microsoft"
            | "windows"
            | "packages"
            | "programs"
            | "connecteddevicesplatform"
            | "comms"
            | "publishers"
            | "temp"
            | "crashdumps"
            | "d3dscache"
            | "nvidia"
            | "amd"
            | "intel"
            | "placeholdertilelogofolder"
            | "virtualstore"
            | "thumbnails"
            | "fontconfig"
            | "mesa_shader_cache"
            | "dconf"
            | "gvfs"
            | "dbus"
            | "systemd"
            | "tracker3"
            | "pip"
            | "uv"
            | "applications"
            | "trash"
            | "flatpak"
            | "containers"
            | "mime"
            | "icons"
            | "themes"
            | "fonts"
            | "keyrings"
            | "pki"
            | "gvfs-metadata"
            | "nautilus"
            | "evolution"
            | "recently-used.xbel"
            | "sounds"
            | "backgrounds"
            | "icc"
            | "go-build"
            | "gstreamer-1.0"
            | "gstreamer-0.10"
    ) || lower.starts_with('.')
}

fn name_looks_installed(name: &str, installed: &HashSet<String>) -> bool {
    let norm = normalize_app_name(name);
    installed.iter().any(|known| {
        known.len() >= 4
            && (norm == *known
                || (norm.len() >= 4 && (norm.contains(known.as_str()) || known.contains(norm.as_str()))))
    })
}

fn scan_leftovers(root: &Path, cancel: &AtomicBool) -> Vec<CleanupEntry> {
    let bases: Vec<PathBuf> = leftover_bases()
        .into_iter()
        .filter(|base| base.starts_with(root) && !is_protected_system_dir(base))
        .collect();
    if bases.is_empty() {
        return Vec::new();
    }
    let installed = installed_app_names(cancel);
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    scan_leftover_bases(&bases, &installed, cancel)
}

fn scan_leftover_bases(bases: &[PathBuf], installed: &HashSet<String>, cancel: &AtomicBool) -> Vec<CleanupEntry> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for base in bases {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let Ok(meta) = fs::symlink_metadata(base) else { continue };
        if !meta.is_dir() || is_link(&meta) || is_protected_system_dir(base) {
            continue;
        }
        let Ok(entries) = fs::read_dir(base) else { continue };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            if out.len() >= MAX_SCAN_ITEMS {
                break;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if !meta.is_dir() || is_link(&meta) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if is_vcs_metadata(name) || is_protected_system_dir(&path) || is_leftover_skipped_name(name) {
                continue;
            }
            if name_looks_installed(name, installed) || crate::ops::is_protected_delete_target(&path) {
                continue;
            }
            if !seen.insert(path.clone()) {
                continue;
            }
            let size = tree_size(&path, cancel);
            if cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            out.push(CleanupEntry { path, size, is_dir: true });
        }
    }
    out.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    out.truncate(MAX_SCAN_ITEMS);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sandbox(tempfile::TempDir);

    impl Sandbox {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn file(&self, name: &str) -> PathBuf {
            let path = self.0.path().join(name);
            fs::write(&path, b"abc").unwrap();
            path
        }

        fn remove(&self, plan: &CleanupPlan) -> CleanupOutcome {
            execute(plan, true, |_| panic!("unexpected trash call"), Some(self.0.path()))
        }
    }

    #[test]
    fn bounded_plan() {
        let dir = Sandbox::new();
        let paths: Vec<_> = (0..=MAX_PLAN_ITEMS).map(|id| dir.file(&id.to_string())).collect();
        let plan = build_plan(dir.0.path(), &paths, None);
        assert!(plan.truncated);
        assert_eq!(plan.items.len(), MAX_PLAN_ITEMS);
        assert_eq!(plan.skipped, 1);
        assert_eq!(plan.total_bytes, MAX_PLAN_ITEMS as u64 * 3);
    }

    #[test]
    fn excludes_root_outside_and_duplicate_paths() {
        let dir = Sandbox::new();
        let other = Sandbox::new();
        let file = dir.file("one");
        let paths = [dir.0.path().to_path_buf(), other.file("two"), file.clone(), file];
        let plan = build_plan(dir.0.path(), &paths, None);
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.skipped, 3);
    }

    #[cfg(unix)]
    #[test]
    fn links_and_redirected_parents_are_never_followed() {
        use std::os::unix::fs::symlink;
        let dir = Sandbox::new();
        let other = Sandbox::new();
        let target = other.file("target");
        let link = dir.0.path().join("link");
        symlink(other.0.path(), &link).unwrap();
        let candidate = dir.file("candidate");
        let plan = build_plan(dir.0.path(), &[link.clone(), link.join("target"), candidate.clone()], None);
        assert_eq!(plan.items.len(), 1);
        fs::remove_file(&candidate).unwrap();
        symlink(&target, &candidate).unwrap();
        let result = dir.remove(&plan);
        assert_eq!((result.deleted, result.skipped), (0, 3));
        assert!(candidate.is_symlink());
        assert!(target.exists());
    }

    #[cfg(unix)]
    #[test]
    fn recursive_delete_leaves_external_target_alone() {
        let dir = Sandbox::new();
        let other = Sandbox::new();
        let target = other.file("keep");
        let folder = dir.0.path().join("folder");
        fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(other.0.path(), folder.join("link")).unwrap();
        let plan = build_plan(dir.0.path(), std::slice::from_ref(&folder), None);
        assert_eq!(dir.remove(&plan).deleted, 1);
        assert!(!folder.exists());
        assert!(target.exists());
    }

    #[test]
    fn empty_folder_cleanup_never_deletes_non_empty_folder() {
        let dir = Sandbox::new();
        let root = dir.0.path();
        let folder = root.join("was-empty");
        fs::create_dir(&folder).unwrap();
        // The folder gained a file after it was offered as an empty candidate.
        fs::write(folder.join("precious.txt"), b"keep me").unwrap();
        let plan = build_empty_plan(root, std::slice::from_ref(&folder), None);
        assert_eq!(plan.items.len(), 1);
        assert!(plan.items[0].is_dir);
        let result = dir.remove(&plan);
        assert_eq!((result.deleted, result.skipped), (0, 1));
        assert!(!result.errors.is_empty());
        assert_eq!(fs::read(folder.join("precious.txt")).unwrap(), b"keep me");
    }

    #[test]
    fn modified_before_delete() {
        let dir = Sandbox::new();
        let file = dir.file("changed");
        let plan = build_plan(dir.0.path(), std::slice::from_ref(&file), None);
        fs::write(&file, b"longer").unwrap();
        let result = dir.remove(&plan);
        assert_eq!((result.deleted, result.skipped, result.freed_bytes), (0, 1, 0));
        assert!(!result.errors.is_empty());
        assert!(file.exists());
    }

    #[test]
    fn trash_only_receives_verified_items() {
        let dir = Sandbox::new();
        let good = dir.file("good");
        let changed = dir.file("changed");
        let plan = build_plan(dir.0.path(), &[good.clone(), changed.clone()], None);
        fs::write(&changed, b"other").unwrap();
        let result = execute(
            &plan,
            false,
            |paths| {
                assert_eq!(paths, std::slice::from_ref(&good));
                Err("cancelled".into())
            },
            Some(dir.0.path()),
        );
        assert_eq!((result.deleted, result.skipped), (0, 2));
        assert_eq!(result.errors.len(), 2);
        assert!(good.exists());
    }

    #[test]
    fn same_size_rewrite_with_changed_time_is_skipped() {
        let dir = Sandbox::new();
        let file = dir.file("rewrite");
        let plan = build_plan(dir.0.path(), std::slice::from_ref(&file), None);
        fs::write(&file, b"xyz").unwrap();
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000))
            .unwrap();
        assert_eq!(dir.remove(&plan).skipped, 1);
        assert_eq!(fs::read(file).unwrap(), b"xyz");
    }

    #[cfg(unix)]
    #[test]
    fn replacement_with_matching_size_and_time_is_skipped() {
        let dir = Sandbox::new();
        let file = dir.file("original");
        let plan = build_plan(dir.0.path(), std::slice::from_ref(&file), None);
        let modified = fs::metadata(&file).unwrap().modified().unwrap();
        let other = dir.file("replacement");
        fs::File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        fs::rename(other, &file).unwrap();
        assert_eq!(dir.remove(&plan).skipped, 1);
        assert!(file.exists());
    }

    #[test]
    fn successful_trash_does_not_claim_reclaimed_space() {
        let dir = Sandbox::new();
        let file = dir.file("move");
        let plan = build_plan(dir.0.path(), std::slice::from_ref(&file), None);
        let result = execute(
            &plan,
            false,
            |batch| {
                assert_eq!(batch, std::slice::from_ref(&file));
                fs::rename(&file, dir.0.path().join("trash")).map_err(|e| e.to_string())
            },
            Some(dir.0.path()),
        );
        assert_eq!((result.deleted, result.skipped, result.freed_bytes), (1, 0, 0));
    }

    #[test]
    fn permanent_delete_appends_json_lines() {
        let dir = Sandbox::new();
        let file = dir.file("file");
        let plan = build_plan(dir.0.path(), std::slice::from_ref(&file), Some(42));
        let result = dir.remove(&plan);
        assert_eq!((result.deleted, result.skipped, result.freed_bytes), (1, 0, 3));
        assert!(!file.exists());
        let log = result.log_path.unwrap();
        assert_eq!(log, dir.0.path().join("cleanup-log.jsonl"));
        assert_eq!(dir.remove(&plan).skipped, 1);
        let lines: Vec<serde_json::Value> = fs::read_to_string(log)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["deleted"], 1);
        assert_eq!(lines[0]["freed_bytes"], 3);
        assert_eq!(lines[0]["free_before"], 42);
        assert_eq!(lines[0]["free_after"], serde_json::json!(result.free_after));
        assert_eq!(lines[1]["skipped"], 1);
    }

    #[test]
    fn big_scanner_sorts_and_caps_largest_files() {
        let dir = Sandbox::new();
        let root = dir.0.path();
        fs::create_dir_all(root.join("nested/deep")).unwrap();
        let write_len = |rel: &str, len: u64| {
            let path = root.join(rel);
            fs::File::create(&path).unwrap().set_len(len).unwrap();
            path
        };
        let small = write_len("tiny.txt", 10);
        let third = write_len("nested/a.bin", 100);
        let first = write_len("top.bin", 300);
        let second = write_len("nested/deep/b.bin", 200);
        let cancel = AtomicBool::new(false);
        let items = scan_big(root, 100, BIG_FILE_LIMIT, &cancel);
        assert_eq!(items.iter().map(|e| e.path.clone()).collect::<Vec<_>>(), vec![first, second, third]);
        assert!(items.iter().all(|e| !e.is_dir && e.path != small));
        // Limit keeps the largest ones only.
        let capped = scan_big(root, 100, 2, &cancel);
        assert_eq!(capped.len(), 2);
        assert_eq!(capped[0].size, 300);
        assert_eq!(capped[1].size, 200);
        // Cancelled scans return nothing.
        let stopped = AtomicBool::new(true);
        assert!(scan_category(root, Category::Big, &stopped).is_empty());
    }

    #[test]
    fn empty_scanner_skips_vcs_symlinks_and_non_empty_dirs() {
        let dir = Sandbox::new();
        let root = dir.0.path();
        // Only empty directories down the chain: report the topmost one.
        fs::create_dir_all(root.join("chain/inner")).unwrap();
        // A non-empty parent with an empty child: report the child.
        fs::create_dir_all(root.join("data/empty_child")).unwrap();
        fs::write(root.join("data/keep.txt"), b"keep").unwrap();
        // VCS metadata is never traversed or suggested.
        fs::create_dir_all(root.join(".git/objects")).unwrap();
        fs::create_dir_all(root.join("project/.hg/store")).unwrap();
        fs::write(root.join("project/file.txt"), b"x").unwrap();
        fs::create_dir_all(root.join(".svn/tmp")).unwrap();
        // A directory that only contains a link is not empty.
        fs::create_dir_all(root.join("linked")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("data"), root.join("linked/to_data")).unwrap();
        #[cfg(not(unix))]
        let _ = fs::write(root.join("linked/file"), b"x");

        let cancel = AtomicBool::new(false);
        let items = scan_category(root, Category::Empty, &cancel);
        let rels: Vec<PathBuf> = items
            .iter()
            .map(|entry| entry.path.strip_prefix(root).unwrap().to_path_buf())
            .collect();
        assert!(rels.contains(&PathBuf::from("chain")));
        assert!(!rels.contains(&PathBuf::from("chain/inner")));
        assert!(rels.contains(&PathBuf::from("data/empty_child")));
        assert!(!rels.contains(&PathBuf::from("data")));
        assert!(!rels.contains(&PathBuf::from("linked")));
        assert!(!rels.iter().any(|p| {
            let s = p.to_string_lossy();
            s.starts_with(".git") || s.starts_with("project/.hg") || s.starts_with(".svn")
        }));
        assert!(!items.iter().any(|e| e.path == root));
        assert!(items.iter().all(|e| e.is_dir && e.size == 0));
    }

    #[test]
    fn junk_scanner_finds_safe_temp_files_and_cache_dirs() {
        let dir = Sandbox::new();
        let root = dir.0.path();

        let temp_file = root.join("work/draft.tmp");
        fs::create_dir_all(temp_file.parent().unwrap()).unwrap();
        fs::write(&temp_file, b"tmp").unwrap();
        let backup = root.join("old.BAK");
        fs::write(&backup, b"backup").unwrap();
        let crash = root.join("crash.dmp");
        fs::write(&crash, b"dump").unwrap();
        let ds = root.join(".DS_Store");
        fs::write(&ds, b"x").unwrap();
        fs::write(root.join("Thumbs.db"), b"x").unwrap();
        fs::write(root.join("Desktop.ini"), b"x").unwrap();
        fs::write(root.join("keep.txt"), b"keep").unwrap();

        // VCS metadata is never scanned for junk.
        fs::create_dir_all(root.join("work/.git")).unwrap();
        fs::write(root.join("work/.git/ignored.tmp"), b"x").unwrap();

        let thumbs = root.join(".cache/thumbnails");
        fs::create_dir_all(&thumbs).unwrap();
        fs::write(thumbs.join("thumb.png"), b"12345").unwrap();

        let temp_dir = root.join("AppData/Local/Temp");
        fs::create_dir_all(&temp_dir).unwrap();
        fs::write(temp_dir.join("session.tmp"), b"1234567").unwrap();

        let browser_cache = root.join("Google/Chrome/User Data/Default/Cache");
        fs::create_dir_all(&browser_cache).unwrap();
        fs::write(browser_cache.join("data_0"), b"123").unwrap();

        let cancel = AtomicBool::new(false);
        let items = scan_category(root, Category::Junk, &cancel);
        let paths: Vec<&PathBuf> = items.iter().map(|e| &e.path).collect();
        assert!(paths.contains(&&temp_file));
        assert!(!paths.contains(&&backup), ".bak is a real user backup, not junk");
        assert!(paths.contains(&&crash));
        assert!(paths.contains(&&ds));
        assert!(paths.contains(&&thumbs));
        assert!(paths.contains(&&temp_dir));
        assert!(paths.contains(&&browser_cache));
        assert!(!paths.iter().any(|p| {
            let s = p.to_string_lossy();
            s.ends_with("Thumbs.db")
                || s.ends_with("Desktop.ini")
                || s.ends_with("keep.txt")
                || s.ends_with("ignored.tmp")
                || s.ends_with("old.BAK")
        }));
        assert!(!paths.iter().any(|p| p.starts_with(root.join(".git"))));
        // Matched directories are reported as a whole with their size.
        let thumbs_entry = items.iter().find(|e| e.path == thumbs).unwrap();
        assert!(thumbs_entry.is_dir);
        assert_eq!(thumbs_entry.size, 5);
        let temp_entry = items.iter().find(|e| e.path == temp_dir).unwrap();
        assert!(temp_entry.is_dir);
        assert_eq!(temp_entry.size, 7);
    }

    #[test]
    fn junk_never_flags_bak_operations_or_unknown_share_dirs() {
        let dir = Sandbox::new();
        let root = dir.0.path();
        let notes = root.join("notes.bak");
        fs::write(&notes, b"real backup").unwrap();
        let operations_cache = root.join("Operations/Cache");
        fs::create_dir_all(&operations_cache).unwrap();
        fs::write(operations_cache.join("data_0"), b"keep").unwrap();
        let share_app = root.join(".local/share/my-app");
        fs::create_dir_all(&share_app).unwrap();
        fs::write(share_app.join("settings.ini"), b"keep").unwrap();

        let cancel = AtomicBool::new(false);
        let junk = scan_category(root, Category::Junk, &cancel);
        assert!(junk.is_empty(), "real user data must not be offered as junk: {junk:?}");

        // An apparent Opera ancestor still matches cache folders, so the fix
        // does not disable browser cache detection altogether.
        let opera_cache = root.join("Opera Software/Opera Stable/Cache");
        fs::create_dir_all(&opera_cache).unwrap();
        fs::write(opera_cache.join("data_0"), b"cache").unwrap();
        let junk = scan_category(root, Category::Junk, &cancel);
        assert_eq!(junk.iter().map(|e| e.path.clone()).collect::<Vec<_>>(), vec![opera_cache]);
    }

    #[cfg(not(windows))]
    #[test]
    fn leftover_bases_never_include_xdg_data_share() {
        let cache = PathBuf::from("/home/user/.cache");
        let share = PathBuf::from("/home/user/.local/share");
        let bases = leftover_bases_from(Some(cache.clone()), Some(share));
        assert_eq!(bases, vec![cache]);
        for base in leftover_bases() {
            assert_ne!(Some(&base), dirs::data_dir().as_ref());
        }
    }

    #[test]
    fn windows_appdata_roots_are_never_leftover_bases() {
        let dir = Sandbox::new();
        let roaming = dir.0.path().join("AppData/Roaming");
        let local = dir.0.path().join("AppData/Local");
        // Real settings/data of programs that may have no uninstall entry.
        for path in [roaming.join("PortableEditor/settings.ini"), local.join("PortableEditor/data.db")] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"keep me").unwrap();
        }
        let bases = windows_leftover_bases(Some(roaming), Some(local));
        assert!(bases.is_empty(), "AppData roots must not be leftover bases: {bases:?}");
        let installed = HashSet::new();
        let cancel = AtomicBool::new(false);
        assert!(scan_leftover_bases(&bases, &installed, &cancel).is_empty());
    }

    #[test]
    fn leftover_scanner_skips_system_and_installed_names() {
        let dir = Sandbox::new();
        let base = dir.0.path().join("cache");
        for name in ["orphan-app", "microsoft", "my-installed-app", ".hidden"] {
            fs::create_dir_all(base.join(name)).unwrap();
            fs::write(base.join(name).join("data.bin"), b"1234").unwrap();
        }
        let mut installed = HashSet::new();
        insert_app_name(&mut installed, "My Installed App");
        let cancel = AtomicBool::new(false);
        let items = scan_leftover_bases(&[base], &installed, &cancel);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path.file_name().and_then(|n| n.to_str()), Some("orphan-app"));
        assert!(items[0].is_dir);
        assert_eq!(items[0].size, 4);
    }
}
