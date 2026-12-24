//! Dragging files out of FolderFox into Explorer or any other app.
//!
//! GPUI handles drags inside the window but has no outbound file drag on
//! Windows. When an internal drag leaves the window, the pane stops it and
//! calls [`start`], which hands the files to OLE's drag loop through a shell
//! data object (`SHCreateDataObject` + `SHDoDragDrop`), as Explorer does.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// Hard cap on the total bytes extracted for one outbound drag.
pub const DRAG_STAGE_LIMIT: u64 = 256 * 1024 * 1024;
/// Staging folders older than this are removed on the next drag.
const DRAG_STAGE_MAX_AGE: Duration = Duration::from_secs(30 * 60);
/// Prefix of folders created under the staging base.
const DRAG_STAGE_PREFIX: &str = "ff-drag-";

/// Private per-user folder for archive drag staging.
fn stage_base() -> PathBuf {
    if let Some(dir) = dirs::cache_dir() {
        dir.join("FolderFox").join("drag")
    } else {
        std::env::temp_dir().join(format!("folderfox-drag-{}", std::process::id()))
    }
}

/// Extracts entries selected inside archives (ZIP/7z/tar/iso/...) into a
/// fresh folder under the user's cache dir, so they can be dragged out as
/// ordinary files. Returns `None` when anything is unsupported, encrypted
/// without a password, or larger than [`DRAG_STAGE_LIMIT`]. Blocking: call
/// from a background task.
pub fn stage_archive_entries(paths: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let base = stage_base();
    stage_archive_entries_in(&base, paths, DRAG_STAGE_LIMIT)
}

/// Like [`stage_archive_entries`] with an explicit base directory and limit.
pub(crate) fn stage_archive_entries_in(base: &Path, paths: &[PathBuf], limit: u64) -> Option<Vec<PathBuf>> {
    if paths.is_empty() {
        return None;
    }
    ensure_base(base)?;
    prune_old_staging(base, SystemTime::now());
    let mut total = 0u64;
    let mut jobs = Vec::with_capacity(paths.len());
    for path in paths {
        let (arc, inner) = crate::fs::archive::split(path)?;
        if inner.is_empty() {
            return None;
        }
        let (bytes, _) = crate::fs::archive::inner_totals(&arc, &inner)?;
        total = total.saturating_add(bytes);
        if total > limit {
            return None;
        }
        jobs.push((arc, inner, bytes));
    }
    let dir = unique_stage_dir(base)?;
    let mut staged = Vec::with_capacity(jobs.len());
    let mut remaining = limit;
    for (arc, inner, bytes) in jobs {
        // Single-file compressed streams like `.bz2` cannot report their
        // uncompressed size ahead of time (`bytes == 0`), so let the remaining
        // shared budget cap extraction instead of passing a zero byte limit.
        let entry_limit = if bytes == 0 { remaining } else { remaining.min(bytes) };
        match crate::fs::archive::extract_limited(&arc, &inner, &dir, entry_limit) {
            Ok(target) => {
                let actual = if bytes == 0 { staged_size(&target) } else { bytes };
                remaining = remaining.saturating_sub(actual);
                staged.push(target);
            }
            Err(_) => {
                let _ = std::fs::remove_dir_all(&dir);
                return None;
            }
        }
    }
    Some(staged)
}

fn staged_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if meta.is_dir() {
        let mut total = 0u64;
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                total = total.saturating_add(staged_size(&entry.path()));
            }
        }
        return total;
    }
    0
}

/// Creates the staging base if needed, refusing symlinks and non-directories.
fn ensure_base(base: &Path) -> Option<()> {
    match std::fs::symlink_metadata(base) {
        Ok(meta) => {
            if !meta.is_dir() {
                return None;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(base).ok()?;
            let meta = std::fs::symlink_metadata(base).ok()?;
            if !meta.is_dir() {
                return None;
            }
        }
        Err(_) => return None,
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o700)).ok()?;
    }
    Some(())
}

fn unique_stage_dir(base: &Path) -> Option<PathBuf> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok()?.as_nanos();
    for _ in 0..64 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("{}{}-{}-{}", DRAG_STAGE_PREFIX, std::process::id(), nanos, seq));
        if std::fs::create_dir(&dir).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                if std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).is_err() {
                    let _ = std::fs::remove_dir(&dir);
                    continue;
                }
            }
            return Some(dir);
        }
    }
    None
}

fn prune_old_staging(base: &Path, now: SystemTime) {
    let Some(cutoff) = now.checked_sub(DRAG_STAGE_MAX_AGE) else { return };
    prune_staging_before(base, cutoff);
}

/// Removes `ff-drag-*` staging folders under `base` whose mtime is older than
/// `cutoff`. Never follows symlinks; refuses a symlinked or non-directory base.
pub(crate) fn prune_staging_before(base: &Path, cutoff: SystemTime) {
    let Ok(base_meta) = std::fs::symlink_metadata(base) else { return };
    if !base_meta.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(base) else { return };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(DRAG_STAGE_PREFIX) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let Ok(modified) = meta.modified() else { continue };
        if modified < cutoff {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// Result of background staging for a Windows OLE drag of archive entries.
#[derive(Clone)]
pub struct DragStage {
    state: Arc<(Mutex<Option<Option<Vec<PathBuf>>>>, Condvar)>,
}

impl Default for DragStage {
    fn default() -> Self {
        Self { state: Arc::new((Mutex::new(None), Condvar::new())) }
    }
}

impl DragStage {
    pub fn new() -> Self {
        Self::default()
    }

    /// Publishes the staged paths (or `None` if staging failed) and wakes waiters.
    pub fn finish(&self, result: Option<Vec<PathBuf>>) {
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(result);
            cv.notify_all();
        }
    }

    /// Blocks until staging finished; returns `None` if it failed or was never
    /// started.
    pub fn wait(&self) -> Option<Vec<PathBuf>> {
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while guard.is_none() {
            guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        guard.clone().flatten()
    }
}

/// Lets go of the mouse capture so OLE's drag loop can take it.
pub fn release_capture() {
    imp::release_capture();
}

/// Whether the mouse is over some other window than the active (our) one,
/// asked from the system. GPUI's position and viewport size can disagree in
/// units (scaled displays), which started OLE drags in the middle of the
/// window, where nothing accepted them.
pub fn cursor_outside_window() -> bool {
    imp::cursor_outside_window()
}

/// Windows: the process runs elevated, so drags into Explorer are blocked.
pub fn elevated() -> bool {
    imp::elevated()
}

/// Runs a native drag of `paths` until the user drops or cancels. Blocks in
/// OLE's modal loop; call it from a task, not from inside an event handler.
pub fn start(paths: Vec<PathBuf>) {
    imp::start(paths);
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;
    use std::sync::Mutex;
    use windows::Win32::Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, S_OK};
    use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
    use windows::Win32::System::Ole::{
        DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, IDropSource, IDropSource_Impl,
    };
    use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
    use windows::core::{BOOL, HRESULT, implement};
    use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        BHID_DataObject, ILFindLastID, IShellFolder, SHBindToParent, SHCreateDataObject,
        SHCreateShellItemArrayFromIDLists, SHDoDragDrop,
    };
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{DATADIR_GET, FORMATETC};
    use windows::Win32::System::DataExchange::GetClipboardFormatNameW;

    pub fn release_capture() {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        }
    }

    pub fn cursor_outside_window() -> bool {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetCursorPos, WindowFromPoint};
        unsafe {
            let ours = GetActiveWindow();
            let mut pt = POINT::default();
            if ours.is_invalid() || GetCursorPos(&mut pt).is_err() {
                return false;
            }
            let under = WindowFromPoint(pt);
            // Nothing there (off screen) counts as outside.
            under.is_invalid() || GetAncestor(under, GA_ROOT) != ours
        }
    }

    /// Debug log: class of the top-level window under the cursor.
    fn window_under_cursor() -> String {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetClassNameW, GetCursorPos, WindowFromPoint};
        unsafe {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() {
                return String::new();
            }
            let root = GetAncestor(WindowFromPoint(pt), GA_ROOT);
            let mut buf = [0u16; 128];
            let n = GetClassNameW(root, &mut buf);
            String::from_utf16_lossy(&buf[..n.max(0) as usize])
        }
    }

    /// Whether this process runs elevated: Windows then blocks drags into
    /// normal-level programs such as Explorer (UIPI).
    pub fn elevated() -> bool {
        crate::winutil::is_elevated()
    }

    /// The drop source: ends the drag on button release or Esc like the
    /// shell's own, and logs what the targets under the cursor accept.
    #[implement(IDropSource)]
    #[derive(Default)]
    struct Source {
        last: Mutex<Option<u32>>,
    }

    impl IDropSource_Impl for Source_Impl {
        fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
            if escape.as_bool() {
                crate::debug_log!("OLE drag: cancelled with Esc");
                DRAGDROP_S_CANCEL
            } else if (keys & MK_LBUTTON).0 == 0 {
                crate::debug_log!(
                    "OLE drag: button released over {:?}, last target effect {:?}",
                    window_under_cursor(),
                    *self.last.lock().unwrap_or_else(|e| e.into_inner())
                );
                DRAGDROP_S_DROP
            } else {
                S_OK
            }
        }

        fn GiveFeedback(&self, effect: DROPEFFECT) -> HRESULT {
            let before = self.last.lock().unwrap_or_else(|e| e.into_inner()).replace(effect.0);
            if before != Some(effect.0) {
                crate::debug_log!("OLE drag: target effect {:#x} (0 = refused, 1 copy, 2 move, 4 link)", effect.0);
            }
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }

    /// The shell's data object for the items, built the way Explorer builds
    /// it: the parent folder's `GetUIObjectOf` with child ids when all items
    /// share a folder, a shell item array's data object otherwise (search
    /// results). `SHCreateDataObject` with no parent folder and absolute ids
    /// gave a data object every drop target refused (effect 0).
    unsafe fn data_object(paths: &[PathBuf], pidls: &[crate::winutil::OwnedPidl], owner: Option<HWND>) -> Option<IDataObject> {
        unsafe {
            let same_folder = paths.windows(2).all(|w| crate::fs::parent_of(&w[0]) == crate::fs::parent_of(&w[1]));
            if same_folder {
                match SHBindToParent::<IShellFolder>(pidls[0].as_ptr(), None) {
                    Ok(folder) => {
                        let children: Vec<*const ITEMIDLIST> =
                            pidls.iter().map(|p| ILFindLastID(p.as_ptr()) as *const ITEMIDLIST).collect();
                        match folder.GetUIObjectOf::<IDataObject>(owner.unwrap_or_default(), &children, None) {
                            Ok(data) => return Some(data),
                            Err(e) => crate::debug_log!("OLE drag: GetUIObjectOf failed: {e}"),
                        }
                    }
                    Err(e) => crate::debug_log!("OLE drag: SHBindToParent failed: {e}"),
                }
            }
            let items: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.as_ptr() as *const _).collect();
            match SHCreateShellItemArrayFromIDLists(&items).and_then(|a| a.BindToHandler::<_, IDataObject>(None, &BHID_DataObject)) {
                Ok(data) => return Some(data),
                Err(e) => crate::debug_log!("OLE drag: shell item array data object failed: {e}"),
            }
            SHCreateDataObject::<Option<&IDataObject>, IDataObject>(None, Some(&items), None).ok()
        }
    }

    /// Debug log: the clipboard formats the data object offers.
    fn log_formats(data: &IDataObject) {
        if std::env::var_os("FOLDERFOX_DEBUG").is_none() {
            return;
        }
        let mut names = Vec::new();
        unsafe {
            if let Ok(formats) = data.EnumFormatEtc(DATADIR_GET.0 as u32) {
                let mut one = [FORMATETC::default()];
                while formats.Next(&mut one, None) == S_OK {
                    let cf = one[0].cfFormat as u32;
                    let mut buf = [0u16; 128];
                    let n = GetClipboardFormatNameW(cf, &mut buf);
                    names.push(if n > 0 { String::from_utf16_lossy(&buf[..n as usize]) } else { format!("#{cf}") });
                    if !one[0].ptd.is_null() {
                        CoTaskMemFree(Some(one[0].ptd as *const _));
                    }
                }
            }
        }
        crate::debug_log!("OLE drag: formats {names:?}");
    }

    pub fn start(paths: Vec<PathBuf>) {
        let mut pidls: Vec<crate::winutil::OwnedPidl> = Vec::with_capacity(paths.len());
        let mut kept: Vec<PathBuf> = Vec::with_capacity(paths.len());
        for path in &paths {
            if let Some(pidl) = crate::fs::shell_pidl(path).ok().and_then(|p| unsafe { crate::winutil::OwnedPidl::from_raw(p) }) {
                pidls.push(pidl);
                kept.push(path.clone());
            }
        }
        crate::debug_log!("OLE drag: {} of {} paths have shell ids", pidls.len(), paths.len());
        if !pidls.is_empty() {
            unsafe {
                let owner = GetActiveWindow();
                let owner = (!owner.is_invalid()).then_some(owner);
                if let Some(data) = data_object(&kept, &pidls, owner) {
                    log_formats(&data);
                    let elevated = elevated();
                    crate::debug_log!("OLE drag: elevated (admin) = {elevated}");
                    let source: IDropSource = Source::default().into();
                    let result = SHDoDragDrop(
                        owner,
                        &data,
                        &source,
                        DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
                    );
                    crate::debug_log!("SHDoDragDrop: {result:?}");
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::PathBuf;

    pub fn start(_: Vec<PathBuf>) {}

    pub fn elevated() -> bool {
        false
    }

    pub fn cursor_outside_window() -> bool {
        false
    }

    pub fn release_capture() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip_with(name: &str, entries: &[(&str, &[u8])]) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let arc = tmp.path().join(name);
        folderfox_archive::zip_arc::write_memory_entries(&arc, entries).unwrap();
        (tmp, arc)
    }

    #[test]
    fn stages_into_private_prefixed_folder() {
        let (_tmp, arc) = zip_with("pack.zip", &[("a.txt", b"alpha")]);
        let base = std::env::temp_dir().join(format!("ff-drag-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let staged = stage_archive_entries_in(&base, &[arc.join("a.txt")], DRAG_STAGE_LIMIT).unwrap();
        let stage_dir = staged[0].parent().unwrap();
        assert!(stage_dir.file_name().unwrap().to_string_lossy().starts_with(DRAG_STAGE_PREFIX));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&base).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::metadata(stage_dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stages_single_file_bz2_with_unknown_size() {
        // bzip2 stream for b"hello bz2 dragout" (17 bytes); single-file bz2
        // archives report `inner_totals == (0, 1)` because size isn't stored.
        const BZ2: &[u8] = &[
            66, 90, 104, 57, 49, 65, 89, 38, 83, 89, 181, 203, 237, 146, 0, 0, 4, 25, 128, 64,
            0, 16, 0, 54, 196, 150, 16, 32, 0, 34, 32, 52, 196, 253, 33, 0, 0, 39, 75, 252, 106,
            114, 134, 4, 43, 23, 114, 69, 56, 80, 144, 181, 203, 237, 146,
        ];
        let tmp = tempfile::tempdir().unwrap();
        let arc = tmp.path().join("note.txt.bz2");
        std::fs::write(&arc, BZ2).unwrap();
        let base = tmp.path().join("drag");
        let staged = stage_archive_entries_in(&base, &[arc.join("note.txt")], 64).unwrap();
        assert_eq!(staged.len(), 1);
        assert_eq!(std::fs::read(&staged[0]).unwrap(), b"hello bz2 dragout");
        // Budget smaller than the real uncompressed size still blocks extraction.
        assert!(stage_archive_entries_in(&base, &[arc.join("note.txt")], 10).is_none());
    }

    #[test]
    fn staging_budget_is_shared_across_all_entries() {
        let (_tmp, arc) = zip_with(
            "pack.zip",
            &[("a.txt", b"12345"), ("b.txt", b"67890")],
        );
        let base = std::env::temp_dir().join(format!("ff-drag-budget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let paths = [arc.join("a.txt"), arc.join("b.txt")];
        assert!(stage_archive_entries_in(&base, &paths, 8).is_none());
        let staged = stage_archive_entries_in(&base, &paths, 10).unwrap();
        assert_eq!(staged.len(), 2);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_base_and_does_not_follow_or_remove_symlinks() {
        use std::os::unix::fs::symlink;

        let (_tmp, arc) = zip_with("pack.zip", &[("a.txt", b"alpha")]);
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        let linked_base = tmp.path().join("drag-link");
        symlink(&real, &linked_base).unwrap();

        assert!(stage_archive_entries_in(&linked_base, &[arc.join("a.txt")], DRAG_STAGE_LIMIT).is_none());
        assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);
        prune_staging_before(&linked_base, SystemTime::now() + Duration::from_secs(3600));
        assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);

        let base = tmp.path().join("drag");
        std::fs::create_dir_all(&base).unwrap();
        let precious = tmp.path().join("precious");
        std::fs::create_dir_all(&precious).unwrap();
        std::fs::write(precious.join("keep.txt"), "keep").unwrap();
        let link = base.join("ff-drag-link");
        symlink(&precious, &link).unwrap();
        let stale = base.join("ff-drag-stale");
        std::fs::create_dir_all(&stale).unwrap();
        let unrelated = base.join("other");
        std::fs::create_dir_all(&unrelated).unwrap();

        prune_staging_before(&base, SystemTime::now() + Duration::from_secs(3600));
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert!(precious.join("keep.txt").exists());
        assert!(!stale.exists());
        assert!(unrelated.exists(), "folders without our prefix must be left alone");

        let file_base = tmp.path().join("not-a-dir");
        std::fs::write(&file_base, "x").unwrap();
        assert!(stage_archive_entries_in(&file_base, &[arc.join("a.txt")], DRAG_STAGE_LIMIT).is_none());
        prune_staging_before(&file_base, SystemTime::now() + Duration::from_secs(3600));
        assert!(file_base.exists());
    }
}
