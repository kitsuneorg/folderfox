//! Directory listing and formatting helpers.
//!
//! On Windows the listing uses `FindFirstFileExW` with `FindExInfoBasic` and
//! `FIND_FIRST_EX_LARGE_FETCH`, which returns names, attributes, sizes and
//! timestamps in one pass without a per-file `stat`.

use crate::i18n::{tr, trf};
use folderfox_core::vpath::{disk_page, git_page};
use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Rarely populated fields of [`Entry`] (search results, Unix symlinks, MTP shell paths),
/// boxed behind `Option<Box<EntryExtra>>` so ordinary directory entries save 64 bytes inline.
#[derive(Clone, Debug, Default)]
pub struct EntryExtra {
    /// The folder of a search result; None for entries of the listed folder.
    pub dir: Option<PathBuf>,
    /// Symlink target as stored (Unix only; None elsewhere).
    pub target: Option<PathBuf>,
    /// Shell parsing path of an item that has no file system path (a file on
    /// a phone over MTP), or a file whose name is not UTF-8.
    pub full: Option<PathBuf>,
    /// Name Windows shows instead of the real one (`desktop.ini`).
    pub label: Option<String>,
    /// Compressed byte size of an archive file entry (zip / compressed stream).
    pub compressed_size: Option<u64>,
}

/// Show the folder names Windows localizes ("Загрузки" for `Downloads`).
pub static LOCALIZED_NAMES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// Show every file size in the list's Size column in KB, matching Windows File Explorer.
pub static SIZE_IN_KB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Cloud sync state of an entry decoded from Windows Cloud Files attributes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum CloudSyncState {
    #[default]
    None,
    OnlineOnly,
    AvailableLocally,
    AlwaysKeepOnDevice,
}

/// Localized label for the optional cloud-status column.
pub fn cloud_sync_label(state: CloudSyncState) -> &'static str {
    match state {
        CloudSyncState::None => "",
        CloudSyncState::OnlineOnly => tr("В облаке"),
        CloudSyncState::AvailableLocally => tr("На устройстве"),
        CloudSyncState::AlwaysKeepOnDevice => tr("Всегда на устройстве"),
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub name_lower: String,
    pub ext: String,
    pub is_dir: bool,
    pub hidden: bool,
    /// Protected system file (hidden + system on Windows, like desktop.ini).
    pub system: bool,
    /// Symlink, junction or other reparse point: not followed when walking.
    pub link: bool,
    /// Symlink whose target does not exist.
    pub broken: bool,
    /// Entry of an encrypted archive (needs a password to unpack).
    pub encrypted: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Windows Cloud Files state; `None` outside cloud sync roots.
    pub sync_state: CloudSyncState,
    pub extra: Option<Box<EntryExtra>>,
}

/// "This PC" in the Windows shell namespace.
#[cfg_attr(not(windows), allow(dead_code))]
pub const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

/// A shell namespace path (phones over MTP) rather than a file system one.
/// A folder of a GVfs mount (under /run/user/<uid>/gvfs), which `gio mount -u`
/// disconnects.
pub fn is_gvfs_mount(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let g = imp::gvfs_root();
        path.starts_with(g) && path != g
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

/// True for a location on a network share: GVfs, a network filesystem
/// mount, a shell (MTP) path, or on Windows a UNC path / remote drive.
#[allow(dead_code)]
pub fn is_network(path: &Path) -> bool {
    let loc = crate::location::Location::parse(path);
    loc.caps().has(crate::location::LocationCaps::NETWORK)
        || is_gvfs_mount(path)
        || (loc.is_on_disk() && imp::is_network(path))
}

/// Longest matching mount point of `path` from the cached mount table.
/// Pure/lexical apart from refreshing the process-wide table once per TTL;
/// never `stat`s the path itself. `None` when no cached mount contains it.
#[cfg(unix)]
pub(crate) fn mount_point_of(path: &Path) -> Option<String> {
    imp::mount_point_of(path)
}

pub use folderfox_core::vpath::{HOME, is_home, is_shell_path};

/// The folder on this computer a program is started in from `path`: disk
/// usage stands for the folder it measures, an archive for the one it lies in,
/// pages without a folder for the home folder. None = it is elsewhere
/// (cloud, phone, network address).
pub fn local_folder(path: &Path) -> Option<PathBuf> {
    use crate::location::Location;
    match Location::parse(path) {
        Location::DiskUsage(target) | Location::Git(target) => {
            target.filter(|d| d.is_dir()).or_else(dirs::home_dir)
        }
        Location::Downloads => dirs::download_dir().or_else(dirs::home_dir),
        Location::Home | Location::Trash | Location::Recent => dirs::home_dir(),
        Location::Shell(_) | Location::Gvfs { .. } | Location::Cloud { .. } => None,
        Location::ArchiveEntry { archive, .. } => archive.parent().filter(|d| d.is_dir()).map(PathBuf::from),
        Location::Local(_) => {
            if path.is_dir() {
                return Some(path.to_path_buf());
            }
            let (archive, _) = archive::split(path)?;
            archive.parent().filter(|d| d.is_dir()).map(PathBuf::from)
        }
    }
}

/// The title of a disk usage page.
pub fn disk_page_title(page: &Path) -> String {
    match disk_page::target(page) {
        Some(dir) => trf("Анализ: {}", &[&display_name(&dir)]),
        None => tr("Анализ диска").to_string(),
    }
}

/// Parent folder; shell paths are split by hand, since their "\\\\?\\usb#..."
/// device segment is not a path prefix.
pub fn parent_of(path: &Path) -> Option<PathBuf> {
    use crate::location::Location;
    match Location::parse(path) {
        Location::Home | Location::Trash | Location::Downloads | Location::Git(_) => None,
        Location::Cloud { .. } => crate::cloud_vfs::parent(path),
        Location::DiskUsage(_) => disk_page::up(path),
        Location::Gvfs { .. } => {
            // smb://nas → none (its parent "smb:" is no place).
            path.parent()
                .map(PathBuf::from)
                .filter(|p| matches!(Location::parse(p), Location::Gvfs { .. }))
        }
        Location::Recent => None,
        Location::Shell(_) => {
            let s = path.to_string_lossy();
            let i = s.rfind('\\')?;
            let parent = &s[..i];
            // "::{This PC}\\\\?\\usb#..." is the device: its parent is This PC.
            let parent = parent.strip_suffix(r"\\\?").unwrap_or(parent);
            (!parent.is_empty()).then(|| PathBuf::from(parent))
        }
        Location::Local(_) | Location::ArchiveEntry { .. } => path.parent().map(PathBuf::from),
    }
}

/// Absolute shell PIDL of a path, also for deep MTP paths (Windows).
/// Free it with CoTaskMemFree.
#[cfg(windows)]
pub fn shell_pidl(path: &Path) -> io::Result<*mut windows::Win32::UI::Shell::Common::ITEMIDLIST> {
    imp::shell_pidl(path)
}

/// Phones and cameras (Windows); empty elsewhere.
pub fn devices() -> Vec<(PathBuf, String)> {
    imp::devices()
}

/// Coarse file kinds for the preview, filters and grouping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    Folder,
    Image,
    Video,
    Audio,
    Document,
    Archive,
    Code,
    Model3d,
    Program,
    Other,
}

impl Category {
    pub const ALL: [Category; 10] = [
        Category::Folder,
        Category::Image,
        Category::Video,
        Category::Audio,
        Category::Document,
        Category::Archive,
        Category::Code,
        Category::Model3d,
        Category::Program,
        Category::Other,
    ];

    pub fn label(self) -> &'static str {
        tr(match self {
            Category::Folder => "Папки",
            Category::Image => "Изображения",
            Category::Video => "Видео",
            Category::Audio => "Аудио",
            Category::Document => "Документы",
            Category::Archive => "Архивы",
            Category::Code => "Код",
            Category::Model3d => "3D-модели",
            Category::Program => "Программы",
            Category::Other => "Прочее",
        })
    }

    pub fn of_ext(ext: &str) -> Category {
        match ext {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff" | "svg" | "heic"
            | "heif" | "avif" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "psd" | "tga" | "qoi" | "jxl" | "jp2" | "j2k"
            | "jpx" | "jfif" | "exr" | "hdr" | "dds" | "orf" | "rw2" | "raf" | "pef" | "srw" | "nrw" => {
                Category::Image
            }
            "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "m4v" | "mpg" | "mpeg"
            | "m2ts" | "3gp" | "vob" => Category::Video,
            "mp3" | "flac" | "wav" | "ogg" | "opus" | "m4a" | "aac" | "wma" | "alac" | "ape" | "mka" => {
                Category::Audio
            }
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp" | "rtf"
            | "txt" | "md" | "epub" | "fb2" | "djvu" | "csv" | "log" => Category::Document,
            "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "iso" | "cab" => {
                Category::Archive
            }
            "rs" | "py" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "c" | "h" | "cpp" | "hpp" | "cc" | "cs"
            | "go" | "java" | "kt" | "swift" | "rb" | "php" | "lua" | "sh" | "ps1" | "bat" | "cmd"
            | "html" | "htm" | "css" | "scss" | "json" | "toml" | "yaml" | "yml" | "xml" | "sql" | "vue"
            | "dart" => Category::Code,
            "stl" | "obj" | "ply" | "3mf" | "gltf" | "glb" | "fbx" | "step" | "stp" => Category::Model3d,
            "exe" | "msi" | "dll" | "appimage" | "deb" | "rpm" | "apk" | "lnk" => Category::Program,
            _ => Category::Other,
        }
    }

    pub fn of(entry: &Entry) -> Category {
        if entry.is_dir { Category::Folder } else { Category::of_ext(&entry.ext) }
    }
}

/// 100 ns intervals between 1601-01-01 and 1970-01-01.
const EPOCH_DIFF: u64 = 116_444_736_000_000_000;

/// Windows FILETIME (100 ns since 1601) to SystemTime; None before 1970.
pub fn filetime_to_system(ft: u64) -> Option<SystemTime> {
    ft.checked_sub(EPOCH_DIFF)
        .filter(|_| ft != 0)
        .map(|t| std::time::UNIX_EPOCH + std::time::Duration::from_nanos(t.saturating_mul(100)))
}

/// The bytes (Unix) or UTF-16 units (Windows) of a name, as hex.
fn raw_hex(name: &std::ffi::OsStr) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        for b in name.as_bytes() {
            let _ = write!(out, "{b:02x}");
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        for u in name.encode_wide() {
            let _ = write!(out, "{u:04x}");
        }
    }
    out
}

impl Entry {
    /// A search result at a full path. Splits on both separators, so it works
    /// for Windows paths on any host.
    pub fn found(
        path: PathBuf,
        is_dir: bool,
        hidden: bool,
        size: u64,
        modified: Option<SystemTime>,
    ) -> Self {
        let text = path.to_string_lossy();
        let cut = text.rfind(['\\', '/']);
        let (dir, name) = match cut {
            Some(i) => (PathBuf::from(&text[..i.max(1)]), text[i + 1..].to_string()),
            None => (PathBuf::new(), text.to_string()),
        };
        // "C:" alone is a relative path; keep the root backslash.
        let dir = if dir.as_os_str().len() == 2 && text.as_bytes().get(1) == Some(&b':') {
            PathBuf::from(format!("{}\\", dir.display()))
        } else {
            dir
        };
        let mut entry = Entry::new(name, is_dir, hidden, if is_dir { 0 } else { size }, modified);
        entry.set_dir(dir);
        entry
    }

    pub fn dir(&self) -> Option<&PathBuf> {
        self.extra.as_deref().and_then(|x| x.dir.as_ref())
    }

    pub fn target(&self) -> Option<&PathBuf> {
        self.extra.as_deref().and_then(|x| x.target.as_ref())
    }

    pub fn full(&self) -> Option<&PathBuf> {
        self.extra.as_deref().and_then(|x| x.full.as_ref())
    }

    pub fn label(&self) -> Option<&str> {
        self.extra.as_deref().and_then(|x| x.label.as_deref())
    }

    pub fn compressed_size(&self) -> Option<u64> {
        self.extra.as_deref().and_then(|x| x.compressed_size)
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn set_label(&mut self, label: String) {
        self.extra.get_or_insert_with(Default::default).label = Some(label);
    }

    pub fn set_compressed_size(&mut self, compressed: Option<u64>) {
        if let Some(compressed) = compressed {
            self.extra.get_or_insert_with(Default::default).compressed_size = Some(compressed);
        } else if let Some(x) = self.extra.as_deref_mut() {
            x.compressed_size = None;
        }
    }

    /// The name on screen: the localized one, else the real one, without its
    /// extension when `extensions` is off.
    pub fn shown(&self, extensions: bool) -> &str {
        if let Some(label) = self.label() {
            return label;
        }
        if !extensions
            && !self.is_dir
            && !self.ext.is_empty()
            && let Some(i) = self.name.rfind('.')
        {
            return &self.name[..i];
        }
        &self.name
    }

    /// What sorting by name compares, in lower case.
    pub fn sort_name(&self) -> std::borrow::Cow<'_, str> {
        match self.label() {
            Some(l) => std::borrow::Cow::Owned(l.to_lowercase()),
            None => std::borrow::Cow::Borrowed(&self.name_lower),
        }
    }

    /// The real or the localized name starts with `low` (lower case).
    pub fn starts_with(&self, low: &str) -> bool {
        self.name_lower.starts_with(low) || self.label().is_some_and(|l| l.to_lowercase().starts_with(low))
    }

    #[allow(dead_code)]
    pub fn into_full(self) -> Option<PathBuf> {
        self.extra.and_then(|x| x.full)
    }

    pub fn set_dir(&mut self, dir: PathBuf) {
        self.extra.get_or_insert_with(Default::default).dir = Some(dir);
    }

    pub fn set_target(&mut self, target: Option<PathBuf>) {
        if let Some(t) = target {
            self.extra.get_or_insert_with(Default::default).target = Some(t);
        } else if let Some(x) = self.extra.as_deref_mut() {
            x.target = None;
        }
    }

    pub fn set_full(&mut self, full: Option<PathBuf>) {
        if let Some(f) = full {
            self.extra.get_or_insert_with(Default::default).full = Some(f);
        } else if let Some(x) = self.extra.as_deref_mut() {
            x.full = None;
        }
    }

    /// Identity within a listing: the name, or the full path for search results.
    pub fn key(&self) -> String {
        self.key_ref().into_owned()
    }

    /// `key` without allocating for items of a folder (only search results,
    /// keyed by their full path, build a string).
    pub fn key_ref(&self) -> std::borrow::Cow<'_, str> {
        match self.dir() {
            // The Recycle Bin: two items may have had the same path.
            Some(_) if self.full().is_some() => {
                std::borrow::Cow::Owned(self.full().unwrap().to_string_lossy().into_owned())
            }
            Some(dir) => std::borrow::Cow::Owned(dir.join(&self.name).to_string_lossy().into_owned()),
            // A name in an old encoding shows with "�", and two such names
            // may show the same: their bytes tell them apart.
            None if self.name.contains('\u{FFFD}') && self.full().is_some() => {
                let raw = self.full().and_then(|f| f.file_name()).map(raw_hex).unwrap_or_default();
                std::borrow::Cow::Owned(format!("{}\u{0}{raw}", self.name))
            }
            None => std::borrow::Cow::Borrowed(&self.name),
        }
    }

    pub fn new(name: String, is_dir: bool, hidden: bool, size: u64, modified: Option<SystemTime>) -> Self {
        let name_lower = name.to_lowercase();
        let ext = if is_dir {
            String::new()
        } else {
            match name_lower.rfind('.') {
                Some(i) if i > 0 => name_lower[i + 1..].to_string(),
                _ => String::new(),
            }
        };
        Self { name, name_lower, ext, is_dir, hidden, system: false, link: false, broken: false, encrypted: false, size, modified, sync_state: CloudSyncState::None, extra: None }
    }

    pub fn type_label(&self) -> String {
        if self.is_dir {
            tr("Папка").into()
        } else if self.ext.is_empty() {
            tr("Файл").into()
        } else {
            trf("{}-файл", &[&self.ext.to_uppercase()])
        }
    }
}

pub fn list_dir(path: &Path) -> io::Result<Vec<Entry>> {
    prof_scope!("fs::list_dir");
    folderfox_core::perf::count_list_dir();
    use crate::location::Location;
    match Location::parse(path) {
        Location::Home | Location::DiskUsage(_) | Location::Downloads | Location::Git(_) => {
            return Ok(Vec::new());
        }
        Location::Trash => return crate::trash::list(),
        Location::Recent => {
            if cfg!(target_os = "linux") {
                return crate::recent_files::list();
            }
            return crate::gvfs::list(path);
        }
        Location::Cloud { .. } => return crate::cloud_vfs::list(path),
        Location::Gvfs { .. } => return crate::gvfs::list(path),
        Location::Shell(_) => return imp::list_shell(path),
        Location::ArchiveEntry { archive, inner, .. } => return archive::list(&archive, &inner),
        Location::Local(_) => {}
    }
    if !path.is_dir()
        && let Some((arc, inner)) = archive::split(path)
    {
        return archive::list(&arc, &inner);
    }
    imp::list_dir(path)
}

/// One item of a real folder, as `list_dir` lists it; `None` when it is gone.
pub fn entry_of(path: &Path) -> Option<Entry> {
    imp::entry_of(path)
}

/// Archives (zip, 7z, tar and tar.gz/zst/xz/bz2, single .gz/.zst/.xz/.bz2 files) browsed as read-only folders. A path like
/// `D:\x\photos.zip\2024\a.jpg` points inside `photos.zip`.
#[path = "fs_archive.rs"]
pub mod archive;

/// Root directories to show in the sidebar ("C:\", "D:\" ... or "/").
pub fn drives() -> Vec<PathBuf> {
    imp::drives()
}

/// Where a sidebar location lives, for its section and icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    /// Phones and cameras (MTP, PTP).
    Device,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DriveInfo {
    pub kind: DriveKind,
    pub path: PathBuf,
    /// Volume label; empty when the drive has none.
    pub label: String,
    /// Free and total bytes; None when unavailable (no media, offline).
    pub space: Option<(u64, u64)>,
    /// Block device (/dev/sdb1) when known (Linux).
    pub device: Option<String>,
    /// Whole disk of the device, for power-off (Linux).
    pub disk: Option<String>,
    /// False for a plugged-in device that is not mounted yet.
    pub mounted: bool,
}

impl DriveInfo {
    /// Sidebar title: "Data (D:)" on Windows, the mount name elsewhere.
    pub fn title(&self) -> String {
        let name = display_name(&self.path);
        if cfg!(windows) {
            if self.label.is_empty() { trf("Диск ({})", &[&name]) } else { format!("{} ({name})", self.label) }
        } else if self.label.is_empty() {
            name
        } else {
            self.label.clone()
        }
    }
}

/// Mounted drives, plus unmounted removable devices on Linux.
pub fn all_drives() -> Vec<DriveInfo> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        drives().into_iter().map(imp::drive_info).collect()
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        imp::all_drives()
    }
}

/// Mounts a block device (udisks) and returns the mount point.
pub fn mount_device(dev: &str) -> Result<PathBuf, String> {
    #[cfg(target_os = "macos")]
    {
        let _ = dev;
        Err(tr("Для управления томами используйте Finder.").into())
    }
    #[cfg(windows)]
    {
        let _ = dev;
        Err(String::new())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        imp::mount_device(dev)
    }
}

/// Unmounts a block device (and the other mounted partitions of its disk) and
/// powers the disk off (udisks). Ok(true): powered off; Ok(false): unmounted
/// but the power could not be removed.
pub fn eject_device(dev: &str, disk: Option<&str>) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        let _ = disk;
        crate::macos::unmount_volume(Path::new(dev), true)
    }
    #[cfg(windows)]
    {
        let _ = (dev, disk);
        Err(String::new())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        imp::eject_device(dev, disk)
    }
}

/// Free and total bytes of the volume that holds `path`.
pub fn space_of(path: &Path) -> Option<(u64, u64)> {
    imp::space_of(path)
}

#[cfg(windows)]
#[path = "fs_win.rs"]
mod imp;

#[cfg(not(windows))]
#[path = "fs_unix.rs"]
mod imp;

/// Natural, diacritic- and case-insensitive comparison ("file2" < "file10",
/// "café" next to "cafe", "ёжик" next to "ежик"), close to Explorer's
/// `StrCmpLogicalW`. Tie-breaks deterministically on the original strings.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    if a.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase())
        && b.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase())
    {
        return natural_cmp_raw(a, b);
    }
    let fa = folderfox_index::fold_for_search(a);
    let fb = folderfox_index::fold_for_search(b);
    natural_cmp_raw(&fa, &fb).then_with(|| a.cmp(b))
}

fn natural_cmp_raw(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let limit = ab.len().min(bb.len());
    let mut i = 0;
    while limit - i >= 8 && ab[i..i + 8] == bb[i..i + 8] {
        i += 8;
    }
    while i < limit && ab[i] == bb[i] {
        i += 1;
    }

    // A mismatch or end of input can split a shared run of digits.
    let ad = ab.get(i).is_some_and(u8::is_ascii_digit);
    let bd = bb.get(i).is_some_and(u8::is_ascii_digit);
    if !ad && !bd {
        return ab[i..].cmp(&bb[i..]);
    }
    let mut start = i;
    while start > 0 && ab[start - 1].is_ascii_digit() {
        start -= 1;
    }
    if start == i && !(ad && bd) {
        // UTF-8 byte order matches scalar order, even inside a code point.
        return ab[i..].cmp(&bb[i..]);
    }

    fn number(bytes: &[u8], start: usize, mut end: usize) -> (&[u8], usize) {
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        let mut significant = start;
        while significant < end && bytes[significant] == b'0' {
            significant += 1;
        }
        (&bytes[significant..end], end - start)
    }

    // The runs differ, so the length tie-breaker always settles equal values.
    let (na, la) = number(ab, start, i);
    let (nb, lb) = number(bb, start, i);
    na.len().cmp(&nb.len()).then_with(|| na.cmp(nb)).then_with(|| la.cmp(&lb))
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["Б", "КБ", "МБ", "ГБ", "ТБ"];
    if bytes < 1024 {
        return format!("{bytes} {}", tr("Б"));
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value < 10.0 {
        format!("{} {}", decimal(value, 1), tr(UNITS[unit]))
    } else {
        format!("{value:.0} {}", tr(UNITS[unit]))
    }
}

/// Formats a byte count in KB (matching Windows File Explorer's Size column: `0 КБ`, `1 КБ`, `1 234 КБ`).
pub fn format_size_kb(bytes: u64) -> String {
    let kb = if bytes == 0 { 0 } else { bytes.div_ceil(1024) };
    let digits = kb.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    let sep = if tr(",") == "." { ',' } else { ' ' };
    for (i, ch) in digits.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            grouped.push(sep);
        }
        grouped.push(ch);
    }
    let grouped: String = grouped.chars().rev().collect();
    format!("{grouped} {}", tr("КБ"))
}

/// Formats a file size for the file list's Size column (respects `SIZE_IN_KB`).
pub fn format_list_size(bytes: u64) -> String {
    if SIZE_IN_KB.load(std::sync::atomic::Ordering::Relaxed) {
        format_size_kb(bytes)
    } else {
        format_size(bytes)
    }
}

/// Compression ratio of `compressed` to `size` as a rounded percentage clamped
/// to 0..=999; `None` when `size` is zero.
pub fn compression_pct(size: u64, compressed: u64) -> Option<u64> {
    if size == 0 {
        return None;
    }
    Some((((compressed as f64 / size as f64) * 100.0).round() as u64).min(999))
}

/// Size column text for an archive entry: `"12,4 МБ (42%)"`.
pub fn format_compressed_size(size: u64, compressed: u64) -> String {
    let base = format_list_size(size);
    match compression_pct(size, compressed) {
        Some(pct) => format!("{base} ({pct}%)"),
        None => base,
    }
}

/// "1,5" / "1.5": a number with the decimal sign of the language.
pub fn decimal(value: f64, digits: usize) -> String {
    format!("{value:.digits$}").replace('.', tr(","))
}

/// [`format_time`] to the second; "time unknown" without one.
pub fn format_time_secs(t: Option<SystemTime>) -> String {
    let Some(t) = t else { return tr("время неизвестно").to_string() };
    let dt: chrono::DateTime<chrono::Local> = t.into();
    let mut out = String::new();
    use std::fmt::Write as _;
    if write!(out, "{}", dt.format(tr("%d.%m.%Y %H:%M:%S"))).is_err() {
        out = dt.format("%Y-%m-%d %H:%M:%S").to_string();
    }
    out
}

/// Which of two modification times is newer, by whole seconds: None when
/// they are equal or one is unknown; `Some(None)` when they differ by less
/// than a second (neither is called newer then).
pub fn newer_of(a: Option<SystemTime>, b: Option<SystemTime>) -> Option<Option<std::cmp::Ordering>> {
    let (a, b) = (a?, b?);
    if a == b {
        return None;
    }
    let diff = a.duration_since(b).or_else(|_| b.duration_since(a)).unwrap_or_default();
    Some((diff.as_secs() >= 1).then(|| a.cmp(&b)))
}

pub fn format_time(t: Option<SystemTime>) -> String {
    match t {
        Some(t) => {
            let dt: chrono::DateTime<chrono::Local> = t.into();
            let mut out = String::new();
            use std::fmt::Write as _;
            // A language file may hold a format that does not exist.
            if write!(out, "{}", dt.format(tr("%d.%m.%Y %H:%M"))).is_err() {
                out = dt.format("%Y-%m-%d %H:%M").to_string();
            }
            out
        }
        None => String::new(),
    }
}

/// `display_name` for titles and the address bar: with the name Windows shows
/// for the folder. Never use it to build a path.
pub fn shown_name(path: &Path) -> String {
    #[cfg(windows)]
    if LOCALIZED_NAMES.load(std::sync::atomic::Ordering::Relaxed)
        && crate::location::Location::parse(path).is_on_disk()
        && path.parent().is_some()
        && !is_network(path)
        && let Some(label) = folderfox_win::localized::folder_label(path)
    {
        return label;
    }
    display_name(path)
}

/// Short title for a tab: the folder name, or the path itself for a root.
pub fn display_name(path: &Path) -> String {
    use crate::location::Location;
    match Location::parse(path) {
        Location::Home => return tr("Главная").into(),
        Location::Cloud { .. } => return crate::cloud_vfs::display_name(path),
        Location::DiskUsage(_) => return disk_page_title(path),
        Location::Git(_) => return git_page::title(path),
        Location::Downloads => return tr("Загрузки").into(),
        Location::Trash => return tr("Корзина").into(),
        Location::Recent => return tr("Недавние").into(),
        Location::Gvfs { .. } => {
            let text = path.to_string_lossy();
            return match text.trim_end_matches('/') {
                "network:" => tr("Сеть").into(),
                "computer:" => tr("Компьютер").into(),
                t => t.rsplit('/').find(|s| !s.is_empty()).unwrap_or(t).to_string(),
            };
        }
        Location::Shell(_) | Location::Local(_) | Location::ArchiveEntry { .. } => {}
    }
    if matches!(Location::parse(path), Location::Shell(_)) {
        // Friendly names are looked up once per path.
        static NAMES: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, String>>> =
            std::sync::Mutex::new(None);
        let lock = || NAMES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = lock().get_or_insert_default().get(path) {
            return n.clone();
        }
        // Asks the device: not under the lock.
        let n = imp::shell_name(path).unwrap_or_else(|| tr("Устройство").into());
        let mut names = lock();
        let names = names.get_or_insert_default();
        if names.len() >= 50_000 {
            names.clear();
        }
        names.insert(path.to_path_buf(), n.clone());
        return n;
    }
    match path.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => {
            let s = path.to_string_lossy();
            let s = s.trim_end_matches(['\\', '/']);
            if s.is_empty() { "/".into() } else { s.to_string() }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_by_whole_seconds_only() {
        use std::cmp::Ordering::*;
        use std::time::Duration;
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let ms = |n| t + Duration::from_millis(n);
        // Same time, or one unknown: neither is newer.
        assert_eq!(newer_of(Some(t), Some(t)), None);
        assert_eq!(newer_of(Some(t), None), None);
        // 27 ms apart: different, but not by a second.
        assert_eq!(newer_of(Some(t), Some(ms(27))), Some(None));
        assert_eq!(newer_of(Some(ms(1500)), Some(t)), Some(Some(Greater)));
        assert_eq!(newer_of(Some(t), Some(ms(60_000))), Some(Some(Less)));
        assert_eq!(format_time_secs(None), tr("время неизвестно"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn names_that_show_the_same_have_their_own_keys() {
        use std::os::unix::ffi::OsStrExt as _;
        let d = std::env::temp_dir().join(format!("folderfox-oddnames-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for raw in [&b"a\xff.txt"[..], &b"a\xfe.txt"[..], &b"plain.txt"[..]] {
            std::fs::write(d.join(std::ffi::OsStr::from_bytes(raw)), "x").unwrap();
        }
        let entries = list_dir(&d).unwrap();
        let mut keys: Vec<String> = entries.iter().map(Entry::key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), 3, "{keys:?}");
        assert!(keys.contains(&"plain.txt".to_string()), "plain names keep their name as key");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["file10", "file2", "File1", "file02b", "a"];
        v.sort_by(|a, b| natural_cmp(&a.to_lowercase(), &b.to_lowercase()));
        assert_eq!(v, vec!["a", "File1", "file2", "file02b", "file10"]);
    }

    #[test]
    fn natural_order_folds_diacritics_and_yo() {
        let mut latin = vec!["caff", "café", "cafe", "café2", "cafe10"];
        latin.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(latin, vec!["cafe", "café", "café2", "cafe10", "caff"]);

        let mut cyr = vec!["ж", "ёж", "еж", "ежик", "ёжик"];
        cyr.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(cyr, vec!["еж", "ёж", "ежик", "ёжик", "ж"]);

        // Equal folded forms tie-break deterministically regardless of input order.
        assert_ne!(natural_cmp("cafe", "café"), Ordering::Equal);
        assert_eq!(natural_cmp("cafe", "café"), natural_cmp("café", "cafe").reverse());
        assert_eq!(natural_cmp("ежик", "ёжик"), natural_cmp("ёжик", "ежик").reverse());
    }

    #[test]
    fn natural_order_is_strictly_transitive_with_mixed_case_and_accents() {
        assert_eq!(natural_cmp("B", "a"), Ordering::Greater);
        assert_eq!(natural_cmp("a", "á"), Ordering::Less);
        assert_eq!(natural_cmp("B", "á"), Ordering::Greater);

        let mut items = vec!["c", "á", "B", "a", "A", "b"];
        items.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(items, vec!["A", "a", "á", "B", "b", "c"]);
    }

    #[test]
    fn sizes() {
        assert_eq!(format_size(512), "512 Б");
        assert_eq!(format_size(1536), "1,5 КБ");
        assert_eq!(format_size(50 * 1024 * 1024), "50 МБ");
    }

    #[test]
    fn shell_parents() {
        let dev = r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#vid_04e8&pid_6860#R58M#{6ac27878}";
        let storage = format!(r"{dev}\SID-{{10001,,123}}");
        assert_eq!(parent_of(Path::new(&storage)).unwrap(), Path::new(dev));
        assert_eq!(parent_of(Path::new(dev)).unwrap(), Path::new(THIS_PC));
        assert!(parent_of(Path::new(THIS_PC)).is_none());
    }

    #[test]
    fn found_entries() {
        let e = Entry::found(PathBuf::from("C:\\dir\\a.TXT"), false, false, 5, None);
        assert_eq!(e.name, "a.TXT");
        assert_eq!(e.ext, "txt");
        assert_eq!(e.dir().map(PathBuf::as_path), Some(Path::new("C:\\dir")));
        assert!(
            std::mem::size_of::<Entry>() <= 120,
            "Entry grew to {} bytes; keep rare fields in EntryExtra",
            std::mem::size_of::<Entry>()
        );
        let root = Entry::found(PathBuf::from("C:\\x"), true, false, 0, None);
        assert_eq!(root.dir().map(PathBuf::as_path), Some(Path::new("C:\\")));
    }

    #[test]
    fn cloud_sync_defaults_and_labels() {
        let e = Entry::new("a.txt".into(), false, false, 1, None);
        assert_eq!(e.sync_state, CloudSyncState::None);
        assert_eq!(cloud_sync_label(CloudSyncState::None), "");
        for state in [
            CloudSyncState::OnlineOnly,
            CloudSyncState::AvailableLocally,
            CloudSyncState::AlwaysKeepOnDevice,
        ] {
            assert!(!cloud_sync_label(state).is_empty(), "{state:?}");
        }
    }

    #[test]
    fn names() {
        assert_eq!(display_name(Path::new("/")), "/");
        assert_eq!(display_name(Path::new("/home/user")), "user");
    }

    #[cfg(unix)]
    #[test]
    fn macos_sidebar_only_lists_direct_visible_volume_mounts() {
        use super::imp::{classify_macos_volume, is_macos_volume};
        use super::DriveKind;
        assert!(is_macos_volume(Path::new("/Volumes/External SSD")));
        for path in ["/", "/System/Volumes/Data", "/Volumes", "/Volumes/.hidden", "/Volumes/A/private", "/Volumes2/A"] {
            assert!(!is_macos_volume(Path::new(path)), "{path}");
        }
        const LOCAL: u32 = 0x1000;
        const ROOTFS: u32 = 0x4000;
        assert_eq!(classify_macos_volume(Path::new("/"), LOCAL | ROOTFS, "apfs", LOCAL, ROOTFS), DriveKind::Fixed);
        assert_eq!(classify_macos_volume(Path::new("/Volumes/USB"), LOCAL, "exfat", LOCAL, ROOTFS), DriveKind::Removable);
        assert_eq!(classify_macos_volume(Path::new("/Volumes/NAS"), 0, "smbfs", LOCAL, ROOTFS), DriveKind::Network);
        assert_eq!(classify_macos_volume(Path::new("/Volumes/SSH"), 0x0001, "fuse", LOCAL, ROOTFS), DriveKind::Network);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_mount_table_contains_boot_volume() {
        assert_eq!(super::mount_point_of(Path::new("/")).as_deref(), Some("/"));
        assert_eq!(super::drives().first().unwrap(), Path::new("/"));
    }

    #[cfg(not(windows))]
    #[test]
    fn network_mount_lookup_is_lexical_and_never_canonicalizes() {
        use super::imp::{Mount, in_network};
        let mount = |point: &str, fstype: &str| Mount {
            point: PathBuf::from(point),
            fstype: fstype.into(),
            #[cfg(target_os = "macos")]
            flags: 0,
        };
        let table = vec![
            mount("/", "ext4"),
            mount("/mnt/nas", "nfs4"),
            mount("/mnt/nas/local", "ext4"),
        ];
        assert!(in_network(&table, Path::new("/mnt/nas/share/file.txt")));
        assert!(in_network(&table, Path::new("/mnt/nas")));
        assert!(!in_network(&table, Path::new("/mnt/nas/local/file.txt")));
        assert!(!in_network(&table, Path::new("/home/user/file.txt")));
        // A path that does not exist cannot cause a blocking stat/canonicalize.
        assert!(in_network(&table, Path::new("/mnt/nas/offline/still/network")));
    }
}

#[cfg(all(test, not(windows)))]
mod lsblk_tests {
    use super::imp::{parse_lsblk, parse_mount_output};
    use std::path::PathBuf;

    const NEW: &str = r#"{"blockdevices":[
      {"name":"sda","path":"/dev/sda","label":null,"size":500107862016,"fstype":null,"mountpoints":[null],"rm":false,"hotplug":false,"type":"disk","model":"Samsung SSD","pkname":null,
       "children":[{"name":"sda1","path":"/dev/sda1","label":null,"size":536870912,"fstype":"vfat","mountpoints":["/boot"],"rm":false,"hotplug":false,"type":"part","model":null,"pkname":"sda"},
                   {"name":"sda2","path":"/dev/sda2","label":null,"size":1,"fstype":"swap","mountpoints":["[SWAP]"],"rm":false,"hotplug":false,"type":"part","model":null,"pkname":"sda"}]},
      {"name":"sdb","path":"/dev/sdb","label":null,"size":16013942784,"fstype":null,"mountpoints":[null],"rm":true,"hotplug":true,"type":"disk","model":"Flash Drive","pkname":null,
       "children":[{"name":"sdb1","path":"/dev/sdb1","label":"STICK","size":16012804096,"fstype":"exfat","mountpoints":[null],"rm":true,"hotplug":true,"type":"part","model":null,"pkname":"sdb"},
                   {"name":"sdb2","path":"/dev/sdb2","label":null,"size":1000,"fstype":"crypto_LUKS","mountpoints":[null],"rm":true,"hotplug":true,"type":"part","model":null,"pkname":"sdb"}]},
      {"name":"sdc","path":"/dev/sdc","label":"RAW","size":"8000000000","fstype":"ext4","mountpoints":["/run/media/u/RAW"],"rm":"1","hotplug":"1","type":"disk","model":"Card","pkname":null}
    ]}"#;

    const OLD: &str = r#"{"blockdevices":[
      {"name":"sdb","path":"/dev/sdb","label":null,"size":"16013942784","fstype":null,"mountpoint":null,"rm":"1","hotplug":"1","type":"disk","model":"Flash Drive","pkname":null,
       "children":[{"name":"sdb1","path":"/dev/sdb1","label":"STICK","size":"16012804096","fstype":"vfat","mountpoint":"/media/u/STICK","rm":"1","hotplug":"1","type":"part","model":null,"pkname":"sdb"}]}
    ]}"#;

    #[test]
    fn new_format() {
        let devs = parse_lsblk(NEW);
        let paths: Vec<&str> = devs.iter().map(|d| d.path.as_str()).collect();
        assert_eq!(paths, ["/dev/sda1", "/dev/sdb1", "/dev/sdc"]);
        assert!(!devs[0].removable);
        let stick = &devs[1];
        assert!(stick.removable && stick.mounts.is_empty());
        assert_eq!((stick.label.as_str(), stick.model.as_str(), stick.disk.as_str()), ("STICK", "Flash Drive", "/dev/sdb"));
        assert_eq!(stick.size, 16012804096);
        assert_eq!(devs[2].mounts, ["/run/media/u/RAW"]);
        assert_eq!(devs[2].size, 8000000000);
        assert!(devs[2].removable);
    }

    #[test]
    fn old_format() {
        let devs = parse_lsblk(OLD);
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].mounts, ["/media/u/STICK"]);
        assert!(devs[0].removable);
        assert_eq!(devs[0].disk, "/dev/sdb");
    }

    #[test]
    fn garbage() {
        assert!(parse_lsblk("").is_empty());
        assert!(parse_lsblk("{\"blockdevices\":5}").is_empty());
    }

    #[test]
    fn mount_output() {
        assert_eq!(
            parse_mount_output("Mounted /dev/sdb1 at /run/media/u/MY STICK.\n"),
            Some(PathBuf::from("/run/media/u/MY STICK"))
        );
        assert_eq!(
            parse_mount_output("Error mounting /dev/sdb1: Object /org/x is already mounted at `/run/media/u/S'.\n"),
            Some(PathBuf::from("/run/media/u/S"))
        );
        assert_eq!(parse_mount_output("Error: nope"), None);
        // Quotes inside the path and a path that ends in dots.
        assert_eq!(
            parse_mount_output("Error mounting /dev/sdb1: Object /x is already mounted at `/run/media/u/it's'.\n"),
            Some(PathBuf::from("/run/media/u/it's"))
        );
        assert_eq!(
            parse_mount_output("Mounted /dev/sdb1 at /run/media/u/a..\n"),
            Some(PathBuf::from("/run/media/u/a."))
        );
    }

    #[test]
    fn mount_unescape() {
        use super::imp::unescape_mount;
        assert_eq!(unescape_mount("/mnt/a\\040b\\011c\\134d\\012e"), std::ffi::OsString::from("/mnt/a b\tc\\d\ne"));
        assert_eq!(unescape_mount("/mnt/x\\9"), std::ffi::OsString::from("/mnt/x\\9"));
    }
}

#[cfg(test)]
mod local_folder_tests {
    use super::*;

    #[test]
    fn programs_start_in_real_folders() {
        let dir = std::env::temp_dir().join(format!("folderfox-local-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("a.zip");
        std::fs::write(&zip, b"x").unwrap();
        assert_eq!(local_folder(&dir).as_deref(), Some(&*dir));
        assert_eq!(local_folder(&disk_page::page(&dir)).as_deref(), Some(&*dir));
        assert_eq!(local_folder(&zip.join("inner")).as_deref(), Some(&*dir));
        for page in [HOME, crate::trash::URI, disk_page::URI] {
            assert_eq!(local_folder(Path::new(page)), dirs::home_dir(), "{page}");
        }
        assert_eq!(local_folder(Path::new("cloud://x/y")), None);
        assert_eq!(local_folder(Path::new("sftp://host/dir")), None);
        assert_eq!(local_folder(&dir.join("none")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// Ignored benchmarks, see docs/DEVELOPING.md.
#[cfg(test)]
#[path = "fs_bench.rs"]
mod bench;
