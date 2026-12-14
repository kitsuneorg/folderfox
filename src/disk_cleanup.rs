//! Snapshot a bounded selection before confirmation and recheck it on the worker.
use std::collections::HashMap;
use std::fs::{self, Metadata};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_PLAN_ITEMS: usize = 2_000;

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
    let mut plan = CleanupPlan {
        root: root.to_owned(),
        items: Vec::new(),
        total_bytes: 0,
        free_before,
        truncated: paths.len() > MAX_PLAN_ITEMS,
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
        let result = if item.is_dir {
            fs::remove_dir_all(path)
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

#[cfg(test)]
mod tests {
    use super::*;

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let root = std::env::temp_dir().join(format!("folderfox-cleanup-{}-{nonce}", std::process::id()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }

        fn file(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, b"abc").unwrap();
            path
        }

        fn remove(&self, plan: &CleanupPlan) -> CleanupOutcome {
            execute(plan, true, |_| panic!("unexpected trash call"), Some(&self.0))
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn bounded_plan() {
        let dir = Sandbox::new();
        let paths: Vec<_> = (0..=MAX_PLAN_ITEMS).map(|id| dir.file(&id.to_string())).collect();
        let plan = build_plan(&dir.0, &paths, None);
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
        let paths = [dir.0.clone(), other.file("two"), file.clone(), file];
        let plan = build_plan(&dir.0, &paths, None);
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
        let link = dir.0.join("link");
        symlink(&other.0, &link).unwrap();
        let candidate = dir.file("candidate");
        let plan = build_plan(&dir.0, &[link.clone(), link.join("target"), candidate.clone()], None);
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
        let folder = dir.0.join("folder");
        fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(&other.0, folder.join("link")).unwrap();
        let plan = build_plan(&dir.0, std::slice::from_ref(&folder), None);
        assert_eq!(dir.remove(&plan).deleted, 1);
        assert!(!folder.exists());
        assert!(target.exists());
    }

    #[test]
    fn modified_before_delete() {
        let dir = Sandbox::new();
        let file = dir.file("changed");
        let plan = build_plan(&dir.0, std::slice::from_ref(&file), None);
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
        let plan = build_plan(&dir.0, &[good.clone(), changed.clone()], None);
        fs::write(&changed, b"other").unwrap();
        let result = execute(
            &plan,
            false,
            |paths| {
                assert_eq!(paths, std::slice::from_ref(&good));
                Err("cancelled".into())
            },
            Some(&dir.0),
        );
        assert_eq!((result.deleted, result.skipped), (0, 2));
        assert_eq!(result.errors.len(), 2);
        assert!(good.exists());
    }

    #[test]
    fn same_size_rewrite_with_changed_time_is_skipped() {
        let dir = Sandbox::new();
        let file = dir.file("rewrite");
        let plan = build_plan(&dir.0, std::slice::from_ref(&file), None);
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
        let plan = build_plan(&dir.0, std::slice::from_ref(&file), None);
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
        let plan = build_plan(&dir.0, std::slice::from_ref(&file), None);
        let result = execute(
            &plan,
            false,
            |batch| {
                assert_eq!(batch, std::slice::from_ref(&file));
                fs::rename(&file, dir.0.join("trash")).map_err(|e| e.to_string())
            },
            Some(&dir.0),
        );
        assert_eq!((result.deleted, result.skipped, result.freed_bytes), (1, 0, 0));
    }

    #[test]
    fn permanent_delete_appends_json_lines() {
        let dir = Sandbox::new();
        let file = dir.file("file");
        let plan = build_plan(&dir.0, std::slice::from_ref(&file), Some(42));
        let result = dir.remove(&plan);
        assert_eq!((result.deleted, result.skipped, result.freed_bytes), (1, 0, 3));
        assert!(!file.exists());
        let log = result.log_path.unwrap();
        assert_eq!(log, dir.0.join("cleanup-log.jsonl"));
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
}
