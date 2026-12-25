//! Directory listing and formatting helpers.
//!
//! On Windows the listing uses `FindFirstFileExW` with `FindExInfoBasic` and
//! `FIND_FIRST_EX_LARGE_FETCH`, which returns names, attributes, sizes and
//! timestamps in one pass without a per-file `stat`.

use crate::i18n::{tr, trf};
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
    #[cfg(unix)]
    {
        let g = imp::gvfs_root();
        path.starts_with(g) && path != g
    }
    #[cfg(not(unix))]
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

/// The start page ("Главная"): drives, pinned and recent folders. A pane
/// shows it like a folder that has no entries; the workspace draws it.
pub const HOME: &str = "folderfox:home";

pub fn is_home(path: &Path) -> bool {
    path.as_os_str() == HOME
}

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

pub fn is_shell_path(path: &Path) -> bool {
    path.to_string_lossy().starts_with("::")
}

/// Parent folder; shell paths are split by hand, since their "\\\\?\\usb#..."
/// device segment is not a path prefix.
pub fn parent_of(path: &Path) -> Option<PathBuf> {
    use crate::location::Location;
    match Location::parse(path) {
        Location::Home | Location::Trash | Location::Downloads | Location::Git(_) => None,
        Location::Cloud { .. } => crate::cloud_vfs::parent(path),
        Location::DiskUsage(_) => crate::disk_usage::up(path),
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
    crate::perf::count_list_dir();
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
    #[cfg(windows)]
    {
        drives().into_iter().map(drive_info).collect()
    }
    #[cfg(not(windows))]
    {
        imp::all_drives()
    }
}

/// Mounts a block device (udisks) and returns the mount point.
pub fn mount_device(dev: &str) -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        let _ = dev;
        Err(String::new())
    }
    #[cfg(not(windows))]
    {
        imp::mount_device(dev)
    }
}

/// Unmounts a block device (and the other mounted partitions of its disk) and
/// powers the disk off (udisks). Ok(true): powered off; Ok(false): unmounted
/// but the power could not be removed.
pub fn eject_device(dev: &str, disk: Option<&str>) -> Result<bool, String> {
    #[cfg(windows)]
    {
        let _ = (dev, disk);
        Err(String::new())
    }
    #[cfg(not(windows))]
    {
        imp::eject_device(dev, disk)
    }
}

/// Label and free space of a drive root. May block on slow or offline
/// drives, so call it off the UI thread.
#[allow(dead_code)]
pub fn drive_info(path: PathBuf) -> DriveInfo {
    imp::drive_info(path)
}

/// Free and total bytes of the volume that holds `path`.
pub fn space_of(path: &Path) -> Option<(u64, u64)> {
    imp::space_of(path)
}

#[cfg(windows)]
mod imp {
    use crate::i18n::tr;
    use super::Entry;
    use std::ffi::c_void;

    /// UNC path or a drive of type DRIVE_REMOTE.
    pub fn is_network(path: &Path) -> bool {
        use windows::Win32::Storage::FileSystem::GetDriveTypeW;
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix("\\\\?\\") {
            if rest.starts_with("UNC\\") || rest.starts_with("unc\\") {
                return true;
            }
            let b = rest.as_bytes();
            if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
                let root: Vec<u16> = format!("{}:\\", b[0] as char).encode_utf16().chain(Some(0)).collect();
                return unsafe { GetDriveTypeW(windows::core::PCWSTR(root.as_ptr())) } == 4;
            }
            return false;
        }
        if s.starts_with("\\\\") && !s.starts_with("\\\\.\\") {
            return true;
        }
        let b = s.as_bytes();
        if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            let root: Vec<u16> = format!("{}:\\", b[0] as char).encode_utf16().chain(Some(0)).collect();
            return unsafe { GetDriveTypeW(windows::core::PCWSTR(root.as_ptr())) } == 4;
        }
        false
    }
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use windows::Win32::Storage::FileSystem::{
        FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch,
        FindFirstFileExW, FindNextFileW, GetLogicalDrives, WIN32_FIND_DATAW,
    };
    use windows::core::PCWSTR;

    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_NO_MORE_FILES: u32 = 18;
    const ATTR_READONLY: u32 = 0x1;
    const ATTR_HIDDEN: u32 = 0x2;
    const ATTR_SYSTEM: u32 = 0x4;
    const ATTR_DIRECTORY: u32 = 0x10;

    /// The path as UTF-16, with the `\\?\` prefix when it is too long for
    /// the classic MAX_PATH APIs.
    fn wide_long(path: &Path) -> Vec<u16> {
        let raw: Vec<u16> = path.as_os_str().encode_wide().collect();
        let bs = b'\\' as u16;
        let has_rel = path.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir));
        if raw.len() < 240
            || raw.starts_with(&[bs, bs, b'?' as u16, bs])
            || raw.starts_with(&[bs, bs, b'.' as u16, bs])
            || !path.is_absolute()
            || has_rel
        {
            return raw;
        }
        // The prefix turns off normalization, so separators must be '\'.
        let raw: Vec<u16> = raw.into_iter().map(|c| if c == b'/' as u16 { bs } else { c }).collect();
        let mut out: Vec<u16> = Vec::with_capacity(raw.len() + 8);
        if raw.starts_with(&[bs, bs]) {
            out.extend("\\\\?\\UNC\\".encode_utf16());
            out.extend_from_slice(&raw[2..]);
        } else {
            out.extend("\\\\?\\".encode_utf16());
            out.extend_from_slice(&raw);
        }
        out
    }

    pub fn space_of(path: &Path) -> Option<(u64, u64)> {
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let (mut free, mut total) = (0u64, 0u64);
        unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), Some(&mut total), None) }
            .ok()
            .filter(|_| total > 0)
            .map(|_| (free, total))
    }

    pub fn drive_info(path: PathBuf) -> super::DriveInfo {
        use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetVolumeInformationW};
        let root: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut label = [0u16; 261];
        let has_label = unsafe {
            GetVolumeInformationW(PCWSTR(root.as_ptr()), Some(&mut label), None, None, None, None)
        }
        .is_ok();
        let label = if has_label {
            let len = label.iter().position(|&c| c == 0).unwrap_or(0);
            String::from_utf16_lossy(&label[..len])
        } else {
            String::new()
        };
        let (mut free, mut total) = (0u64, 0u64);
        let space = unsafe {
            GetDiskFreeSpaceExW(PCWSTR(root.as_ptr()), Some(&mut free), Some(&mut total), None)
        }
        .is_ok()
        .then_some((free, total))
        .filter(|&(_, total)| total > 0);
        use windows::Win32::Storage::FileSystem::GetDriveTypeW;
        // DRIVE_REMOVABLE 2, DRIVE_REMOTE 4, DRIVE_CDROM 5.
        let kind = match unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } {
            2 | 5 => super::DriveKind::Removable,
            4 => super::DriveKind::Network,
            _ => super::DriveKind::Fixed,
        };
        // A mapped drive without a volume label shows its share: \\server\share.
        let label = if label.is_empty() && kind == super::DriveKind::Network {
            remote_name(&path).unwrap_or_default()
        } else {
            label
        };
        super::DriveInfo { kind, path, label, space, device: None, disk: None, mounted: true }
    }

    // ---- shell namespace (phones over MTP and other non-file-system places)

    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
    use windows::Win32::UI::Shell::{
        IEnumIDList, IShellFolder, IShellFolder2, SHGDNF, SHGetDesktopFolder, SHGetNameFromIDList,
        SHParseDisplayName, SIGDN_NORMALDISPLAY, StrRetToStrW,
    };
    use windows::core::{Interface as _, PWSTR};

    /// Absolute PIDLs of shell items seen in listings, by parsing path. MTP
    /// parsing names cannot be parsed back (E_INVALIDARG for the full name,
    /// "file not found" relative to the parent), so items are found by the
    /// PIDL the shell gave for them while listing their folder.
    static PIDLS: std::sync::Mutex<Option<std::collections::HashMap<String, Vec<u8>>>> =
        std::sync::Mutex::new(None);

    fn remember(path: &str, parent_prefix: &str, abs: *const ITEMIDLIST) {
        use windows::Win32::UI::Shell::ILGetSize;
        unsafe {
            let n = ILGetSize(Some(abs)) as usize;
            if n == 0 {
                return;
            }
            let bytes = std::slice::from_raw_parts(abs as *const u8, n).to_vec();
            let mut map = PIDLS.lock().unwrap_or_else(|e| e.into_inner());
            let map = map.get_or_insert_with(Default::default);
            if map.len() >= 100_000 {
                // Evict items outside the active folder first so large MTP folders aren't wiped mid-scan.
                let prefix = parent_prefix.to_lowercase();
                map.retain(|k, _| k.starts_with(&prefix));
                if map.len() >= 100_000 {
                    let drop_n = map.len() / 2;
                    let drop_keys: Vec<String> = map.keys().take(drop_n).cloned().collect();
                    for k in drop_keys {
                        map.remove(&k);
                    }
                }
            }
            map.insert(path.to_lowercase(), bytes);
        }
    }

    fn cached(path: &Path) -> Option<*mut ITEMIDLIST> {
        use windows::Win32::System::Com::CoTaskMemAlloc;
        let map = PIDLS.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = map.as_ref()?.get(&path.to_string_lossy().to_lowercase())?;
        unsafe {
            let p = CoTaskMemAlloc(bytes.len()) as *mut u8;
            if p.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            Some(p as *mut ITEMIDLIST)
        }
    }

    /// Absolute PIDL of a path (free it with CoTaskMemFree): from the cache
    /// of listed items, by parsing, or by looking the item up in its
    /// parent folder's listing.
    pub fn shell_pidl(path: &Path) -> io::Result<*mut ITEMIDLIST> {
        let _com = crate::winutil::ComGuard::sta();
        if let Some(p) = cached(path) {
            return Ok(p);
        }
        let w = crate::winutil::to_wide(path.as_os_str());
        let mut pidl = std::ptr::null_mut();
        let whole = unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None) };
        if whole.is_ok() && !pidl.is_null() {
            return Ok(pidl);
        }
        let err = io::Error::other(whole.err().map(|e| e.message()).unwrap_or_default());
        #[allow(clippy::disallowed_methods)]
        if !super::is_shell_path(path) {
            return Err(err);
        }
        // Listing the parent remembers its children, this one included.
        let parent = super::parent_of(path).ok_or(err)?;
        list_shell(&parent)?;
        cached(path).ok_or_else(|| io::Error::other(tr("элемент не найден на устройстве")))
    }

    fn pidl_of(path: &Path) -> io::Result<crate::winutil::OwnedPidl> {
        let raw = shell_pidl(path)?;
        unsafe { crate::winutil::OwnedPidl::from_raw(raw) }.ok_or_else(|| io::Error::other("null pidl"))
    }

    fn name_of(folder: &IShellFolder, child: *const ITEMIDLIST, flags: u32) -> Option<String> {
        unsafe {
            let mut sr = STRRET::default();
            folder.GetDisplayNameOf(child, SHGDNF(flags as _), &mut sr).ok()?;
            let mut p = PWSTR::null();
            StrRetToStrW(&mut sr, Some(child), &mut p).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        }
    }

    /// Lists a shell folder given by its parsing name ("::{CLSID}\..."),
    /// e.g. a phone's storage. Entries carry their own parsing path in `full`.
    pub fn list_shell(path: &Path) -> io::Result<Vec<Entry>> {
        use windows::Win32::Storage::EnhancedStorage::{PKEY_DateModified, PKEY_Size};
        use windows::Win32::System::Variant::{PSTIME_FLAGS, VariantToFileTime, VariantToUInt64};
        const SHCONTF: u32 = 0x20 | 0x40 | 0x80; // folders, non-folders, hidden
        const SFGAO_FOLDER: u32 = 0x2000_0000;
        const SFGAO_STREAM: u32 = 0x0040_0000;
        unsafe {
            let _com = crate::winutil::ComGuard::sta();
            let pidl = pidl_of(path)?;
            let parent_prefix = path.to_string_lossy();
            let desktop = SHGetDesktopFolder().map_err(|e| io::Error::other(e.message()))?;
            let folder: windows::core::Result<IShellFolder> =
                if (*pidl.as_const()).mkid.cb == 0 { Ok(desktop) } else { desktop.BindToObject(pidl.as_const(), None) };
            let folder = folder.map_err(|e| io::Error::other(e.message()))?;
            let details: Option<IShellFolder2> = folder.cast().ok();
            let mut en: Option<IEnumIDList> = None;
            folder.EnumObjects(windows::Win32::Foundation::HWND::default(), SHCONTF as _, &mut en).ok().map_err(|e| io::Error::other(e.message()))?;
            let Some(en) = en else { return Ok(Vec::new()) };
            let mut out = Vec::new();
            loop {
                let mut item = [std::ptr::null_mut::<ITEMIDLIST>()];
                let mut got = 0u32;
                if en.Next(&mut item, Some(&mut got)).is_err() || got == 0 || item[0].is_null() {
                    break;
                }
                let Some(child_owned) = crate::winutil::OwnedPidl::from_raw(item[0]) else { break };
                let child = child_owned.as_const();
                let name = name_of(&folder, child, 0x1).unwrap_or_default(); // SHGDN_INFOLDER
                let full = name_of(&folder, child, 0x8000).map(PathBuf::from); // SHGDN_FORPARSING
                let mut attrs = SFGAO_FOLDER | SFGAO_STREAM;
                let _ = folder.GetAttributesOf(&[child], &mut attrs as *mut u32 as *mut _);
                // Zip files are folders and streams: list them as files.
                let is_dir = attrs & SFGAO_FOLDER != 0 && attrs & SFGAO_STREAM == 0;
                let (mut size, mut modified) = (0u64, None);
                if let Some(d) = &details {
                    if let Ok(v) = d.GetDetailsEx(child, &PKEY_Size) {
                        size = VariantToUInt64(&v).unwrap_or(0);
                    }
                    if let Ok(v) = d.GetDetailsEx(child, &PKEY_DateModified)
                        && let Ok(ft) = VariantToFileTime(&v, PSTIME_FLAGS(0))
                    {
                        modified = super::filetime_to_system(
                            ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64,
                        );
                    }
                }
                if let Some(full) = &full {
                    let abs = windows::Win32::UI::Shell::ILCombine(Some(pidl.as_const()), Some(child));
                    if let Some(abs_owned) = crate::winutil::OwnedPidl::from_raw(abs) {
                        remember(&full.to_string_lossy(), &parent_prefix, abs_owned.as_const());
                    }
                }
                let mut entry = Entry::new(name, is_dir, false, if is_dir { 0 } else { size }, modified);
                entry.set_full(full);
                out.push(entry);
            }
            Ok(out)
        }
    }

    /// Phones, cameras and other non-file-system items of "This PC".
    pub fn devices() -> Vec<(PathBuf, String)> {
        list_shell(Path::new(super::THIS_PC))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|e| {
                let is_dir = e.is_dir;
                let name = e.name.clone();
                let full = e.into_full()?;
                #[allow(clippy::disallowed_methods)]
                let is_shell = super::is_shell_path(&full);
                (is_dir && is_shell).then_some((full, name))
            })
            .collect()
    }

    /// Display name of a shell path ("Galaxy S23 › Внутренняя память").
    pub fn shell_name(path: &Path) -> Option<String> {
        unsafe {
            let _com = crate::winutil::ComGuard::sta();
            let pidl = pidl_of(path).ok()?;
            let name = SHGetNameFromIDList(pidl.as_const(), SIGDN_NORMALDISPLAY).ok()?;
            let s = name.to_string().ok();
            CoTaskMemFree(Some(name.0 as *const _));
            s
        }
    }

    fn remote_name(path: &Path) -> Option<String> {
        use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
        use windows::core::PWSTR;
        let letter: Vec<u16> = path.to_string_lossy().trim_end_matches('\\').encode_utf16().chain(Some(0)).collect();
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = unsafe { WNetGetConnectionW(PCWSTR(letter.as_ptr()), Some(PWSTR(buf.as_mut_ptr())), &mut len) };
        if ok.0 != 0 {
            return None;
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        Some(String::from_utf16_lossy(&buf[..n]))
    }

    pub fn list_dir(path: &Path) -> io::Result<Vec<Entry>> {
        // Avoid 21-second Windows SMB stall on sleeping or offline servers.
        if !folderfox_win::netprobe::path_reachable(path) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                tr("Сетевой сервер не отвечает"),
            ));
        }
        let mut pattern: Vec<u16> = wide_long(path);
        if !matches!(pattern.last(), Some(&c) if c == b'\\' as u16 || c == b'/' as u16) {
            pattern.push(b'\\' as u16);
        }
        pattern.push(b'*' as u16);
        pattern.push(0);

        let mut data = WIN32_FIND_DATAW::default();
        let found = unsafe {
            FindFirstFileExW(
                PCWSTR(pattern.as_ptr()),
                FindExInfoBasic,
                &mut data as *mut _ as *mut c_void,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        let handle = match found {
            Ok(h) => h,
            // An empty drive root has no "." / ".." and reports "not found".
            Err(e) if win32_code(&e) == ERROR_FILE_NOT_FOUND => return Ok(Vec::new()),
            Err(e) => return Err(io::Error::from_raw_os_error(win32_code(&e) as i32)),
        };

        // Windows marks folders that have a desktop.ini as read-only or system.
        let labels = super::LOCALIZED_NAMES.load(std::sync::atomic::Ordering::Relaxed) && !is_network(path);
        let in_sync_root = !is_network(path) && {
            let roots = folderfox_win::syncroots::discover_cfapi_roots_cached();
            folderfox_win::syncroots::is_path_in_sync_roots(path, &roots)
        };
        let mut out = Vec::with_capacity(256);
        let result = loop {
            if let Some(mut entry) = convert(&data, in_sync_root) {
                if entry.link {
                    entry.set_target(read_link_target(&path.join(&entry.name)));
                }
                if labels
                    && entry.is_dir
                    && data.dwFileAttributes & (ATTR_READONLY | ATTR_SYSTEM) != 0
                    && let Some(label) = folderfox_win::localized::folder_label(&path.join(&entry.name))
                {
                    entry.set_label(label);
                }
                out.push(entry);
            }
            if let Err(e) = unsafe { FindNextFileW(handle, &mut data) } {
                let code = win32_code(&e);
                break if code == ERROR_NO_MORE_FILES {
                    Ok(())
                } else {
                    Err(io::Error::from_raw_os_error(code as i32))
                };
            }
        };
        unsafe {
            let _ = FindClose(handle);
        }
        result.map(|()| out)
    }

    /// One item, as `list_dir` would list it.
    pub fn entry_of(path: &Path) -> Option<Entry> {
        let mut name: Vec<u16> = wide_long(path);
        name.push(0);
        let mut data = WIN32_FIND_DATAW::default();
        let handle = unsafe {
            FindFirstFileExW(
                PCWSTR(name.as_ptr()),
                FindExInfoBasic,
                &mut data as *mut _ as *mut c_void,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        }
        .ok()?;
        unsafe {
            let _ = FindClose(handle);
        }
        let in_sync_root = !is_network(path) && {
            let roots = folderfox_win::syncroots::discover_cfapi_roots_cached();
            folderfox_win::syncroots::is_path_in_sync_roots(path, &roots)
        };
        let mut entry = convert(&data, in_sync_root)?;
        if entry.link {
            entry.set_target(read_link_target(path));
        }
        Some(entry)
    }

    fn read_link_target(path: &Path) -> Option<PathBuf> {
        let target = std::fs::read_link(path).ok()?;
        let s = target.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            Some(PathBuf::from(format!(r"\\{rest}")))
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            Some(PathBuf::from(rest))
        } else {
            Some(target)
        }
    }

    /// Win32 error code out of an HRESULT_FROM_WIN32 value.
    fn win32_code(e: &windows::core::Error) -> u32 {
        (e.code().0 as u32) & 0xFFFF
    }

    fn convert(d: &WIN32_FIND_DATAW, in_sync_root: bool) -> Option<Entry> {
        let len = d.cFileName.iter().position(|&c| c == 0).unwrap_or(d.cFileName.len());
        let name = String::from_utf16_lossy(&d.cFileName[..len]);
        if name == "." || name == ".." {
            return None;
        }
        let attrs = d.dwFileAttributes;
        let is_dir = attrs & ATTR_DIRECTORY != 0;
        let hidden = attrs & (ATTR_HIDDEN | ATTR_SYSTEM) != 0;
        let size = ((d.nFileSizeHigh as u64) << 32) | d.nFileSizeLow as u64;
        let ft = ((d.ftLastWriteTime.dwHighDateTime as u64) << 32)
            | d.ftLastWriteTime.dwLowDateTime as u64;
        let modified = super::filetime_to_system(ft);
        let mut entry = Entry::new(name, is_dir, hidden, if is_dir { 0 } else { size }, modified);
        entry.system = attrs & ATTR_HIDDEN != 0 && attrs & ATTR_SYSTEM != 0;
        entry.sync_state =
            match folderfox_win::syncroots::cloud_sync_state_in_root(attrs, d.dwReserved0, in_sync_root) {
                folderfox_win::syncroots::CloudSyncState::Local => super::CloudSyncState::None,
                folderfox_win::syncroots::CloudSyncState::OnlineOnly => super::CloudSyncState::OnlineOnly,
                folderfox_win::syncroots::CloudSyncState::AvailableLocally => {
                    super::CloudSyncState::AvailableLocally
                }
                folderfox_win::syncroots::CloudSyncState::AlwaysKeepOnDevice => {
                    super::CloudSyncState::AlwaysKeepOnDevice
                }
            };
        // Only mark actual symlinks (0xA000000C) and junctions/mount points (0xA0000003) as links,
        // avoiding OneDrive Files On-Demand placeholders and AppExecLinks.
        entry.link = attrs & 0x400 != 0 && matches!(d.dwReserved0, 0xA000_000C | 0xA000_0003);
        Some(entry)
    }

    pub fn drives() -> Vec<PathBuf> {
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| PathBuf::from(format!("{}:\\", (b'A' + i) as char)))
            .collect()
    }
}

#[cfg(not(windows))]
mod imp {
    use crate::i18n::{tr, trf};
    use super::Entry;
    use std::io;
    use std::path::{Path, PathBuf};

    pub fn list_dir(path: &Path) -> io::Result<Vec<Entry>> {
        let mut out = Vec::new();
        for item in std::fs::read_dir(path)? {
            let Ok(item) = item else { continue };
            let link = item.file_type().is_ok_and(|t| t.is_symlink());
            out.push(make_entry(&item.path(), item.file_name(), link, item.metadata().ok()));
        }
        Ok(out)
    }

    /// One item, as `list_dir` would list it.
    pub fn entry_of(path: &Path) -> Option<Entry> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        let link = meta.file_type().is_symlink();
        Some(make_entry(path, path.file_name()?.to_os_string(), link, Some(meta)))
    }

    fn make_entry(path: &Path, name: std::ffi::OsString, link: bool, lmeta: Option<std::fs::Metadata>) -> Entry {
        // A name in an old encoding: shown as it can be, opened by its path.
        let odd = name.to_str().is_none().then(|| path.to_path_buf());
        let name = name.to_string_lossy().into_owned();
        // The metadata does not follow links: stat the target of a link (one
        // extra syscall per link) so folders behave as folders.
        let mut meta = lmeta;
        let mut broken = false;
        if link {
            match std::fs::metadata(path) {
                Ok(m) => meta = Some(m),
                Err(_) => broken = true,
            }
        }
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let size = meta.as_ref().map_or(0, |m| m.len());
        let modified = meta.and_then(|m| m.modified().ok());
        let hidden = name.starts_with('.');
        let mut entry = Entry::new(name, is_dir, hidden, if is_dir { 0 } else { size }, modified);
        entry.link = link;
        if link {
            entry.broken = broken;
            entry.set_target(std::fs::read_link(path).ok());
        }
        entry.set_full(odd);
        entry
    }

    /// Network filesystems shown in the "Сеть" section.
    const NET_FS: &[&str] = &[
        "nfs", "nfs4", "cifs", "smb3", "smbfs", "fuse.sshfs", "fuse.rclone", "fuse.s3fs", "davfs",
        "fuse.davfs2", "9p", "afs", "ceph", "glusterfs", "fuse.glusterfs",
    ];

    pub(super) struct Mount {
        pub(super) point: PathBuf,
        pub(super) fstype: String,
    }

    /// How long a mount-table snapshot is reused for hot paths such as
    /// `is_network` (hover, refresh). Short enough to notice a new share.
    const MOUNT_TTL: std::time::Duration = std::time::Duration::from_secs(2);
    static MOUNT_CACHE: std::sync::Mutex<Option<(std::time::Instant, std::sync::Arc<Vec<Mount>>)>> =
        std::sync::Mutex::new(None);

    fn cached_mounts() -> std::sync::Arc<Vec<Mount>> {
        let mut guard = MOUNT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, table)) = &*guard
            && at.elapsed() < MOUNT_TTL
        {
            return table.clone();
        }
        let table = std::sync::Arc::new(mounts());
        *guard = Some((std::time::Instant::now(), table.clone()));
        table
    }

    /// /proc/mounts escapes space, tab, newline and backslash as \NNN octal.
    pub(super) fn unescape_mount(s: &str) -> std::ffi::OsString {
        use std::os::unix::ffi::OsStringExt;
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
                let v = (b[i + 1] - b'0') as u32 * 64 + (b[i + 2] - b'0') as u32 * 8 + (b[i + 3] - b'0') as u32;
                out.push(v as u8);
                i += 4;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        std::ffi::OsString::from_vec(out)
    }

    fn mounts() -> Vec<Mount> {
        let Ok(text) = std::fs::read_to_string("/proc/mounts") else { return Vec::new() };
        text.lines()
            .filter_map(|line| {
                let mut it = line.split_whitespace();
                let (_, point, fstype) = (it.next()?, it.next()?, it.next()?);
                Some(Mount { point: PathBuf::from(unescape_mount(point)), fstype: fstype.to_string() })
            })
            .collect()
    }

    fn longest_mount<'a>(table: &'a [Mount], path: &Path) -> Option<&'a Mount> {
        table
            .iter()
            .filter(|m| path.starts_with(&m.point))
            .max_by_key(|m| m.point.as_os_str().len())
    }

    /// Longest-prefix mount lookup, purely lexical: no stat or canonicalize,
    /// so a dead network mount can never block the UI thread.
    pub(super) fn in_network(table: &[Mount], path: &Path) -> bool {
        longest_mount(table, path).is_some_and(|m| NET_FS.contains(&m.fstype.as_str()))
    }

    /// Longest matching mount point from the already-cached mount table:
    /// zero per-file `stat`, safe on the UI thread during drag moves.
    pub(super) fn mount_point_of(path: &Path) -> Option<String> {
        let table = cached_mounts();
        longest_mount(&table, path).map(|m| m.point.to_string_lossy().into_owned())
    }

    /// True when the longest matching mount of `path` is a network filesystem.
    pub fn is_network(path: &Path) -> bool {
        in_network(&cached_mounts(), path)
    }

    /// Expected GVfs mount root path (`/run/user/<uid>/gvfs`), pure and zero-I/O.
    pub(super) fn gvfs_root() -> &'static Path {
        static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        ROOT.get_or_init(|| {
            let uid = unsafe { libc::getuid() };
            PathBuf::from(format!("/run/user/{uid}/gvfs"))
        })
        .as_path()
    }

    /// GVFS (GNOME/GTK) exposes phones, cameras and network shares opened in
    /// the desktop as folders under /run/user/<uid>/gvfs.
    pub fn gvfs_dir() -> Option<PathBuf> {
        let dir = gvfs_root().to_path_buf();
        dir.is_dir().then_some(dir)
    }

    /// Disk filesystems; their mounts outside the system tree are drives
    /// (ZFS datasets like /tank, a second disk at /data...).
    const DISK_FS: &[&str] = &[
        "zfs", "btrfs", "ext4", "ext3", "ext2", "xfs", "f2fs", "bcachefs", "ntfs", "ntfs3", "fuseblk", "exfat",
        "vfat", "jfs", "reiserfs", "nilfs2",
    ];

    /// Mount points of the OS itself, not shown as drives.
    fn is_system_mount(p: &str) -> bool {
        const SYSTEM: &[&str] = &[
            "/boot", "/efi", "/usr", "/var", "/etc", "/opt", "/srv", "/tmp", "/proc", "/sys", "/dev", "/run",
            "/snap", "/nix", "/root", "/home/.snapshots", "/.snapshots", "/swap",
        ];
        p == "/"
            || SYSTEM.iter().any(|s| p == *s || p.strip_prefix(s).is_some_and(|rest| rest.starts_with('/')))
                && !p.starts_with("/run/media/")
    }

    /// "/" plus removable mounts, other local disks (ZFS too), network
    /// filesystems and GVFS locations.
    pub fn drives() -> Vec<PathBuf> {
        let mut out = vec![PathBuf::from("/")];
        for m in mounts() {
            let p = m.point.to_string_lossy();
            let removable = ["/media/", "/run/media/", "/mnt/"].iter().any(|r| p.starts_with(r));
            let disk = DISK_FS.contains(&m.fstype.as_str()) && !is_system_mount(&p);
            if (removable || disk || NET_FS.contains(&m.fstype.as_str())) && !out.contains(&m.point) {
                out.push(m.point);
            }
        }
        if let Some(gvfs) = gvfs_dir()
            && let Ok(items) = std::fs::read_dir(gvfs)
        {
            for item in items.flatten() {
                out.push(item.path());
            }
        }
        out
    }

    /// "mtp:host=Xiaomi_Mi_9_ab12" → (Device, "Xiaomi Mi 9 ab12"), and so on.
    fn gvfs_label(name: &str) -> (super::DriveKind, String) {
        use super::DriveKind::{Device, Network};
        let (scheme, rest) = name.split_once(':').unwrap_or((name, ""));
        let field = |key: &str| {
            rest.split(',').find_map(|kv| kv.strip_prefix(key).map(|v| v.replace('_', " ")))
        };
        let host = field("host=").unwrap_or_default();
        match scheme {
            "mtp" => (Device, if host.is_empty() { tr("MTP-устройство").into() } else { host }),
            "gphoto2" => (Device, trf("Камера {}", &[&host]).trim().to_string()),
            "smb-share" => {
                let server = field("server=").unwrap_or_default();
                let share = field("share=").unwrap_or_default();
                (Network, trf("{} на {}", &[&share, &server]))
            }
            "sftp" => (Network, format!("SFTP {host}")),
            "ftp" | "ftps" => (Network, format!("FTP {host}")),
            "dav" | "davs" => (Network, format!("WebDAV {host}")),
            "afc" => (Device, "iPhone".into()),
            _ => (Network, name.to_string()),
        }
    }

    pub fn drive_info(path: PathBuf) -> super::DriveInfo {
        use super::DriveKind;
        let text = path.to_string_lossy().into_owned();
        let in_gvfs = gvfs_dir().is_some_and(|g| path.starts_with(g));
        let (kind, label) = if path == Path::new("/") {
            (DriveKind::Fixed, tr("Система").to_string())
        } else if in_gvfs {
            gvfs_label(&super::display_name(&path))
        } else {
            let fstype = mounts().into_iter().find(|m| m.point == path).map(|m| m.fstype).unwrap_or_default();
            let kind = if NET_FS.contains(&fstype.as_str()) {
                DriveKind::Network
            } else if ["/media/", "/run/media/"].iter().any(|r| text.starts_with(r)) {
                DriveKind::Removable
            } else {
                DriveKind::Fixed
            };
            (kind, String::new())
        };
        // statvfs on a phone over MTP can be slow but works; skip it for none.
        let space = statvfs(&path);
        super::DriveInfo { kind, path, label, space, device: None, disk: None, mounted: true }
    }

    /// A filesystem block device seen by lsblk.
    #[derive(Clone, Debug, PartialEq)]
    pub struct BlockDev {
        pub path: String,
        pub label: String,
        pub size: u64,
        pub fstype: String,
        pub mounts: Vec<String>,
        pub removable: bool,
        pub model: String,
        /// Whole disk the partition belongs to (for power-off).
        pub disk: String,
    }

    fn json_flag(v: Option<&serde_json::Value>) -> bool {
        match v {
            Some(serde_json::Value::Bool(b)) => *b,
            Some(serde_json::Value::String(s)) => s == "1" || s == "true",
            Some(serde_json::Value::Number(n)) => n.as_u64() == Some(1),
            _ => false,
        }
    }

    fn json_str(v: Option<&serde_json::Value>) -> String {
        v.and_then(|v| v.as_str()).unwrap_or("").trim().to_string()
    }

    /// Partitions and bare disks with a mountable filesystem from `lsblk -J`
    /// output (new `mountpoints` and old `mountpoint` formats). A removable
    /// flag is inherited from the parent disk. LUKS containers and other
    /// "*_member" or swap signatures are skipped.
    pub fn parse_lsblk(json: &str) -> Vec<BlockDev> {
        fn walk(node: &serde_json::Value, parent_rm: bool, disk: &str, model: &str, depth: u32, out: &mut Vec<BlockDev>) {
            if depth > 8 {
                return;
            }
            let name = json_str(node.get("name"));
            let mut path = json_str(node.get("path"));
            if path.is_empty() && !name.is_empty() {
                path = format!("/dev/{name}");
            }
            let removable = parent_rm || json_flag(node.get("rm")) || json_flag(node.get("hotplug"));
            let kind = json_str(node.get("type"));
            let own_model = json_str(node.get("model"));
            let model = if own_model.is_empty() { model } else { own_model.as_str() };
            let disk = if disk.is_empty() { path.as_str() } else { disk };
            let children = node.get("children").and_then(|c| c.as_array());
            let fstype = json_str(node.get("fstype"));
            let skip_fs = fstype.is_empty()
                || fstype == "swap"
                || fstype == "crypto_LUKS"
                || fstype.ends_with("_member");
            let leaf_ok = match kind.as_str() {
                "part" | "crypt" => true,
                "disk" => children.is_none_or(|c| c.is_empty()),
                _ => false,
            };
            if leaf_ok && !skip_fs && !path.is_empty() {
                let mut mounts: Vec<String> = node
                    .get("mountpoints")
                    .and_then(|m| m.as_array())
                    .map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let single = json_str(node.get("mountpoint"));
                if !single.is_empty() {
                    mounts.push(single);
                }
                mounts.retain(|m| m.starts_with('/'));
                mounts.dedup();
                let size = match node.get("size") {
                    Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
                    Some(serde_json::Value::String(s)) => s.trim().parse().unwrap_or(0),
                    _ => 0,
                };
                out.push(BlockDev {
                    path: path.clone(),
                    label: json_str(node.get("label")),
                    size,
                    fstype,
                    mounts,
                    removable,
                    model: model.to_string(),
                    disk: disk.to_string(),
                });
            }
            for child in children.into_iter().flatten() {
                walk(child, removable, disk, model, depth + 1, out);
            }
        }
        let mut out = Vec::new();
        let Ok(root) = serde_json::from_str::<serde_json::Value>(json) else { return out };
        for node in root.get("blockdevices").and_then(|b| b.as_array()).into_iter().flatten() {
            walk(node, false, "", "", 0, &mut out);
        }
        out
    }

    /// Runs a command with a time limit; Err carries a readable message.
    fn run_limited(cmd: &str, args: &[&str], secs: u64) -> Result<(bool, String, String), std::io::Error> {
        use std::io::Read;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        let mut command = Command::new(cmd);
        command
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let mut out = child.stdout.take();
        let mut err = child.stderr.take();
        let out_t = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(o) = out.as_mut() {
                let _ = o.take(4 << 20).read_to_string(&mut s);
            }
            s
        });
        let err_t = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(e) = err.as_mut() {
                let _ = e.take(1 << 20).read_to_string(&mut s);
            }
            s
        });
        let started = Instant::now();
        let status = loop {
            if let Some(st) = child.try_wait()? {
                break Some(st);
            }
            if started.elapsed() > Duration::from_secs(secs) {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        let out = out_t.join().unwrap_or_default();
        let err = err_t.join().unwrap_or_default();
        match status {
            Some(st) => Ok((st.success(), out, err)),
            None => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, tr("Команда не ответила вовремя"))),
        }
    }

    fn lsblk() -> Vec<BlockDev> {
        for cols in [
            "NAME,PATH,LABEL,SIZE,FSTYPE,MOUNTPOINTS,RM,HOTPLUG,TYPE,MODEL,PKNAME",
            "NAME,PATH,LABEL,SIZE,FSTYPE,MOUNTPOINT,RM,HOTPLUG,TYPE,MODEL,PKNAME",
        ] {
            if let Ok((true, out, _)) = run_limited("lsblk", &["-J", "-b", "-o", cols], 2) {
                return parse_lsblk(&out);
            }
        }
        Vec::new()
    }

    /// Mounted drives plus unmounted removable partitions (USB sticks that
    /// no automounter picked up), with device names for mount and eject.
    pub fn all_drives() -> Vec<super::DriveInfo> {
        use super::{DriveInfo, DriveKind};
        let blocks = lsblk();
        let mut out: Vec<DriveInfo> = drives().into_iter().map(drive_info).collect();
        for d in &mut out {
            let text = d.path.to_string_lossy().into_owned();
            if let Some(b) = blocks.iter().find(|b| b.mounts.iter().any(|m| Path::new(m) == d.path)) {
                d.device = Some(b.path.clone());
                d.disk = Some(b.disk.clone());
                if b.removable && d.kind == DriveKind::Fixed && !is_system_mount(&text) {
                    d.kind = DriveKind::Removable;
                }
            }
        }
        for b in blocks.iter().filter(|b| b.removable && b.mounts.is_empty()) {
            let label = if !b.label.is_empty() {
                b.label.clone()
            } else if !b.model.is_empty() {
                b.model.clone()
            } else {
                trf("Флешка {}", &[&super::format_size(b.size)])
            };
            out.push(DriveInfo {
                kind: DriveKind::Removable,
                path: PathBuf::from(&b.path),
                label,
                space: None,
                device: Some(b.path.clone()),
                disk: Some(b.disk.clone()),
                mounted: false,
            });
        }
        out
    }

    /// "Mounted /dev/sdb1 at /run/media/u/L" or "...already mounted at `/x'.".
    pub fn parse_mount_output(text: &str) -> Option<PathBuf> {
        let rest = if let Some((_, r)) = text.split_once("already mounted at") {
            // Between the first backtick and the LAST quote (the path may contain either).
            let r = r.trim();
            let start = r.find('`')? + 1;
            let end = r.rfind('\'').filter(|e| *e >= start)?;
            r[start..end].to_string()
        } else {
            text.lines().find_map(|l| {
                let p = l.trim().strip_prefix("Mounted ")?.split_once(" at ")?.1;
                // One sentence-ending '.' only; a path may legitimately end in dots.
                Some(p.trim().strip_suffix('.').unwrap_or(p.trim()).to_string())
            })?
        };
        rest.starts_with('/').then(|| PathBuf::from(rest))
    }

    fn udisks_error(e: std::io::Error) -> String {
        if e.kind() == std::io::ErrorKind::NotFound { tr("нужен пакет udisks2").to_string() } else { e.to_string() }
    }

    /// Mounts a block device through udisks and returns its mount point.
    pub fn mount_device(dev: &str) -> Result<PathBuf, String> {
        if !dev.starts_with("/dev/") {
            return Err(tr("Неверное устройство").to_string());
        }
        let (ok, out, err) =
            run_limited("udisksctl", &["mount", "-b", dev, "--no-user-interaction"], 15).map_err(udisks_error)?;
        if let Some(p) = parse_mount_output(&out).or_else(|| parse_mount_output(&err)) {
            return Ok(p);
        }
        let err = err.trim();
        if ok {
            Err(tr("Не удалось определить точку монтирования").to_string())
        } else if err.is_empty() {
            Err(tr("Не удалось подключить устройство").to_string())
        } else {
            Err(err.to_string())
        }
    }

    /// Unmounts a partition, then the other mounted partitions of the same
    /// disk, then powers the disk off. Ok(false): unmounted, power stays on.
    pub fn eject_device(dev: &str, disk: Option<&str>) -> Result<bool, String> {
        if !dev.starts_with("/dev/") {
            return Err(tr("Неверное устройство").to_string());
        }
        let unmount = |d: &str| -> Result<(), String> {
            let (ok, _, err) =
                run_limited("udisksctl", &["unmount", "-b", d, "--no-user-interaction"], 15).map_err(udisks_error)?;
            if !ok && !err.contains("not mounted") {
                let err = err.trim();
                return Err(if err.is_empty() { tr("Не удалось отмонтировать").to_string() } else { err.to_string() });
            }
            Ok(())
        };
        unmount(dev)?;
        let Some(disk) = disk.filter(|d| d.starts_with("/dev/")) else { return Ok(false) };
        // Other partitions of the same disk must go too, or the power-off fails.
        for b in lsblk().into_iter().filter(|b| b.disk == disk && b.path != dev && !b.mounts.is_empty()) {
            unmount(&b.path).map_err(|e| crate::i18n::trf("Раздел {} не отмонтирован: {}", &[&b.path, &crate::i18n::say(&e)]))?;
        }
        let powered = matches!(
            run_limited("udisksctl", &["power-off", "-b", disk, "--no-user-interaction"], 15),
            Ok((true, _, _))
        );
        Ok(powered)
    }

    pub fn list_shell(_: &Path) -> io::Result<Vec<Entry>> {
        Err(io::Error::other(tr("только в Windows")))
    }

    pub fn devices() -> Vec<(PathBuf, String)> {
        Vec::new()
    }

    pub fn shell_name(_: &Path) -> Option<String> {
        None
    }

    pub fn space_of(path: &Path) -> Option<(u64, u64)> {
        statvfs(path)
    }

    #[cfg(unix)]
    fn statvfs(path: &Path) -> Option<(u64, u64)> {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        let block = if st.f_frsize > 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
        let total = (st.f_blocks as u64).saturating_mul(block);
        (total > 0).then_some(((st.f_bavail as u64).saturating_mul(block), total))
    }

    #[cfg(not(unix))]
    fn statvfs(_: &Path) -> Option<(u64, u64)> {
        None
    }
}

/// Natural, case-insensitive comparison ("file2" < "file10"), close to
/// Explorer's `StrCmpLogicalW`. Callers pass lowercased strings.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut ai, mut bi) = (0usize, 0usize);
    while ai < ab.len() && bi < bb.len() {
        if ab[ai].is_ascii_digit() && bb[bi].is_ascii_digit() {
            let a_start = ai;
            while ai < ab.len() && ab[ai].is_ascii_digit() {
                ai += 1;
            }
            let b_start = bi;
            while bi < bb.len() && bb[bi].is_ascii_digit() {
                bi += 1;
            }
            let na = &ab[a_start..ai];
            let nb = &bb[b_start..bi];
            let ta = &na[na.iter().position(|&c| c != b'0').unwrap_or(na.len())..];
            let tb = &nb[nb.iter().position(|&c| c != b'0').unwrap_or(nb.len())..];
            let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb)).then_with(|| na.len().cmp(&nb.len()));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ca = a[ai..].chars().next().unwrap();
            let cb = b[bi..].chars().next().unwrap();
            if ca != cb {
                return ca.cmp(&cb);
            }
            ai += ca.len_utf8();
            bi += cb.len_utf8();
        }
    }
    (ab.len() - ai).cmp(&(bb.len() - bi))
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
        Location::DiskUsage(_) => return crate::disk_usage::title(path),
        Location::Git(_) => return crate::git_ui::title(path),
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

    #[cfg(not(windows))]
    #[test]
    fn network_mount_lookup_is_lexical_and_never_canonicalizes() {
        use super::imp::{Mount, in_network};
        let table = vec![
            Mount { point: PathBuf::from("/"), fstype: "ext4".into() },
            Mount { point: PathBuf::from("/mnt/nas"), fstype: "nfs4".into() },
            Mount { point: PathBuf::from("/mnt/nas/local"), fstype: "ext4".into() },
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
        assert_eq!(local_folder(&crate::disk_usage::page(&dir)).as_deref(), Some(&*dir));
        assert_eq!(local_folder(&zip.join("inner")).as_deref(), Some(&*dir));
        for page in [HOME, crate::trash::URI, crate::disk_usage::URI] {
            assert_eq!(local_folder(Path::new(page)), dirs::home_dir(), "{page}");
        }
        assert_eq!(local_folder(Path::new("cloud://x/y")), None);
        assert_eq!(local_folder(Path::new("sftp://host/dir")), None);
        assert_eq!(local_folder(&dir.join("none")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
