//! Single source of truth for FolderFox locations, capabilities, and file transfer planning.
//!
//! All path-kind classification lives here instead of ad-hoc `is_home` / `is_uri` /
//! `is_trash` checks scattered across UI surfaces and handlers.
//!
//! Two-phase classification:
//! - [`Location::parse`]: pure, zero-I/O, safe in `render()` and UI-thread event handlers.
//! - [`Location::probe`]: blocking (loader/background threads only); detects archive entries
//!   and whether an archive format is writable.

#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};

use crate::fs;
use crate::i18n::{tr, trf};
use crate::ops::FileOp;
use crate::util::{path_eq, path_starts_with};

/// Typed classification of every location a FolderFox pane or tab can display.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    /// Ordinary local filesystem directory (or file path on disk).
    Local(PathBuf),
    /// Path inside an archive (`foo.zip/sub/dir`). Detected only by [`Location::probe`].
    ArchiveEntry {
        archive: PathBuf,
        inner: String,
        writable: bool,
    },
    /// Remote cloud account location (`cloud://<account>/<rel>`).
    Cloud {
        account: String,
        rel: String,
    },
    /// Windows Shell / MTP namespace path (`::...`).
    Shell(PathBuf),
    /// GVfs / network URI (`smb://`, `sftp://`, `network:///`, etc.).
    Gvfs {
        uri: PathBuf,
        browsed: bool,
    },
    /// Start page (`folderfox:home`).
    Home,
    /// Recycle Bin (`trash:///`).
    Trash,
    /// Recently used files (`recent:///`).
    Recent,
    /// Embedded downloads manager (`downloads:///`).
    Downloads,
    /// Embedded disk usage analyzer (`disk:///` or `disk:///<dir>`).
    DiskUsage(Option<PathBuf>),
    /// Embedded Git panel (`git:///` or `git:///<dir>`).
    Git(Option<PathBuf>),
}

/// Bitflag capability set derived exhaustively from [`Location`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub struct LocationCaps(u16);

impl LocationCaps {
    /// Displays file/folder rows in `FilePane`.
    pub const ROWS: Self = Self(1 << 0);
    /// Can accept copied/moved/pasted/dropped files into it.
    pub const PASTE: Self = Self(1 << 1);
    /// Can create a new subfolder here.
    pub const MKDIR: Self = Self(1 << 2);
    /// Real local filesystem folder on disk (not Home, Trash, Recent, Archive, Cloud, Shell, GVfs, or Page).
    pub const ON_DISK: Self = Self(1 << 3);
    /// Can be recursively walked on disk (Disk Usage, Duplicate Finder, Content Search).
    pub const WALK: Self = Self(1 << 4);
    /// Restorable in sessions and named workspaces without `Path::is_dir()`.
    pub const RESTORE_AS_IS: Self = Self(1 << 5);
    /// Dropping local items onto this location moves them to the Recycle Bin.
    pub const DROP_RECYCLES: Self = Self(1 << 6);
    /// Dedicated embedded app page (not a standard file list).
    pub const PAGE: Self = Self(1 << 7);
    /// Should be recorded in Workspace's recent locations history.
    pub const CAN_RECENT: Self = Self(1 << 8);
    /// Valid side for two-pane folder comparison (`on_compare`).
    pub const COMPARE_TARGET: Self = Self(1 << 9);
    /// Network or remote-mounted location (used for netcache / size throttling).
    pub const NETWORK: Self = Self(1 << 10);

    pub const fn has(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    pub const fn without(self, flag: Self) -> Self {
        Self(self.0 & !flag.0)
    }
}

impl std::ops::BitOr for LocationCaps {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl Location {
    /// Pure, zero-I/O classification of `path`. Safe in `render()` and UI handlers.
    ///
    /// Never probes the disk, so paths inside archives appear as [`Location::Local`]
    /// until refined by [`Location::probe`] on a background/loader thread.
    #[allow(clippy::disallowed_methods)]
    pub fn parse(path: &Path) -> Self {
        if fs::is_home(path) {
            return Self::Home;
        }
        if crate::trash::is_trash(path) {
            return Self::Trash;
        }
        if crate::recent_files::is_recent(path) {
            return Self::Recent;
        }
        if crate::downloads_ui::is_page(path) {
            return Self::Downloads;
        }
        if crate::disk_usage::is_page(path) {
            return Self::DiskUsage(crate::disk_usage::target(path));
        }
        if crate::git_ui::is_page(path) {
            return Self::Git(crate::git_ui::target(path));
        }
        if crate::cloud_vfs::is_cloud(path) {
            return match crate::cloud_vfs::parse(path) {
                Some((account, rel)) => Self::Cloud { account, rel },
                None => Self::Cloud { account: String::new(), rel: String::new() },
            };
        }
        if fs::is_shell_path(path) {
            return Self::Shell(path.to_path_buf());
        }
        if crate::gvfs::is_scheme_uri(path) {
            return Self::Gvfs {
                uri: path.to_path_buf(),
                browsed: crate::gvfs::is_browsed(path),
            };
        }
        Self::Local(path.to_path_buf())
    }

    /// Blocking classification for background/loader threads: detects archive paths
    /// and whether the enclosing archive format supports writes.
    pub fn probe(path: &Path) -> Self {
        match Self::parse(path) {
            Self::Local(p) => match fs::archive::split(&p) {
                Some((archive, inner)) => {
                    let writable = fs::archive::writable(&archive);
                    Self::ArchiveEntry { archive, inner, writable }
                }
                None => Self::Local(p),
            },
            other => other,
        }
    }

    /// Exhaustive capability lookup (no wildcard arm).
    pub fn caps(&self) -> LocationCaps {
        use LocationCaps as C;
        match self {
            Self::Local(_) => {
                C::ROWS | C::PASTE | C::MKDIR | C::ON_DISK | C::WALK | C::CAN_RECENT | C::COMPARE_TARGET
            }
            Self::ArchiveEntry { writable, .. } => {
                let base = C::ROWS | C::RESTORE_AS_IS | C::CAN_RECENT | C::COMPARE_TARGET;
                if *writable { base | C::PASTE } else { base }
            }
            Self::Cloud { account, rel } => {
                let mut c = C::ROWS | C::RESTORE_AS_IS | C::CAN_RECENT | C::COMPARE_TARGET | C::NETWORK;
                if !account.is_empty() {
                    let p = crate::cloud_vfs::make(account, rel);
                    if crate::cloud_vfs::allows(&p, folderfox_cloud::Op::Upload) {
                        c = c | C::PASTE;
                    }
                    if crate::cloud_vfs::allows(&p, folderfox_cloud::Op::Mkdir) {
                        c = c | C::MKDIR;
                    }
                }
                c
            }
            Self::Shell(_) => {
                C::ROWS | C::PASTE | C::MKDIR | C::RESTORE_AS_IS | C::CAN_RECENT | C::COMPARE_TARGET | C::NETWORK
            }
            Self::Gvfs { .. } => C::ROWS | C::RESTORE_AS_IS | C::CAN_RECENT | C::COMPARE_TARGET | C::NETWORK,
            Self::Recent => C::ROWS | C::RESTORE_AS_IS | C::COMPARE_TARGET,
            Self::Trash => C::ROWS | C::RESTORE_AS_IS | C::DROP_RECYCLES | C::COMPARE_TARGET,
            Self::Home => C::RESTORE_AS_IS | C::PAGE,
            Self::Downloads => C::RESTORE_AS_IS | C::PAGE,
            Self::DiskUsage(_) => C::RESTORE_AS_IS | C::PAGE,
            Self::Git(_) => C::RESTORE_AS_IS | C::PAGE,
        }
    }

    /// Canonical `PathBuf` representation (session/history storage format).
    pub fn to_path(&self) -> PathBuf {
        match self {
            Self::Local(p) => p.clone(),
            Self::ArchiveEntry { archive, inner, .. } => {
                if inner.is_empty() {
                    archive.clone()
                } else {
                    archive.join(inner)
                }
            }
            Self::Cloud { account, rel } => {
                if account.is_empty() {
                    PathBuf::from("cloud://")
                } else {
                    crate::cloud_vfs::make(account, rel)
                }
            }
            Self::Shell(p) => p.clone(),
            Self::Gvfs { uri, .. } => uri.clone(),
            Self::Home => PathBuf::from(fs::HOME),
            Self::Trash => PathBuf::from(crate::trash::URI),
            Self::Recent => PathBuf::from(crate::recent_files::URI),
            Self::Downloads => PathBuf::from(crate::downloads_ui::URI),
            Self::DiskUsage(Some(dir)) => crate::disk_usage::page_of_root(dir),
            Self::DiskUsage(None) => PathBuf::from(crate::disk_usage::URI),
            Self::Git(Some(dir)) => crate::git_ui::page(dir),
            Self::Git(None) => PathBuf::from(crate::git_ui::URI),
        }
    }

    pub fn is_page(&self) -> bool {
        self.caps().has(LocationCaps::PAGE)
    }

    pub fn is_on_disk(&self) -> bool {
        self.caps().has(LocationCaps::ON_DISK)
    }

    pub fn is_virtual_layout(&self) -> bool {
        !self.caps().has(LocationCaps::ON_DISK)
    }

    pub fn is_trash(&self) -> bool {
        matches!(self, Self::Trash)
    }

    pub fn is_home(&self) -> bool {
        matches!(self, Self::Home)
    }

    pub fn is_cloud(&self) -> bool {
        matches!(self, Self::Cloud { .. })
    }

    /// Representative samples covering every variant (used by matrix & invariant tests).
    #[cfg(test)]
    pub fn samples(local_dir: &Path) -> Vec<Self> {
        let dir = local_dir.to_path_buf();
        vec![
            Self::Local(dir.clone()),
            Self::ArchiveEntry {
                archive: dir.join("sample.zip"),
                inner: "sub".into(),
                writable: true,
            },
            Self::ArchiveEntry {
                archive: dir.join("sample.7z"),
                inner: "sub".into(),
                writable: false,
            },
            Self::Cloud { account: "acc".into(), rel: "docs".into() },
            Self::Shell(PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\Phone")),
            Self::Gvfs { uri: PathBuf::from("smb://nas/share"), browsed: false },
            Self::Gvfs { uri: PathBuf::from("network:///"), browsed: true },
            Self::Home,
            Self::Trash,
            Self::Recent,
            Self::Downloads,
            Self::DiskUsage(None),
            Self::DiskUsage(Some(dir.clone())),
            Self::Git(None),
            Self::Git(Some(dir)),
        ]
    }
}

/// Overlay context combining a pane's base [`Location`] with ephemeral search mode.
///
/// Search is an overlay (not a `Location` variant): the base folder, history stack,
/// and session snapshot remain intact while search results are displayed.
#[derive(Clone, Copy, Debug)]
pub struct ViewCtx<'a> {
    pub loc: &'a Location,
    pub searching: bool,
}

impl<'a> ViewCtx<'a> {
    pub fn caps(&self) -> LocationCaps {
        let base = self.loc.caps();
        if self.searching {
            // Search results always present a file list (even when launched from Home),
            // while stripping folder-target mutations (`PASTE`, `MKDIR`).
            (base | LocationCaps::ROWS)
                .without(LocationCaps::PASTE)
                .without(LocationCaps::MKDIR)
        } else {
            base
        }
    }
}

/// Resolved transfer action shared by drag hints, `drop_files`, F5/F6, Paste, Shelf, and StatusBar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferPlan {
    Copy,
    Move,
    Recycle,
    AddToArchive,
    Upload,
}

impl TransferPlan {
    pub fn to_file_op(self) -> FileOp {
        match self {
            Self::Copy | Self::AddToArchive | Self::Upload => FileOp::Copy,
            Self::Move => FileOp::Move,
            Self::Recycle => FileOp::Recycle,
        }
    }
}

/// Reason a transfer cannot proceed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferRefusal {
    EmptySources,
    SourceNotTransferable,
    NotAFolder,
    ReadOnlyArchive,
    IntoItself,
    SamePlace,
    CloudUnsupported,
    TrashRequiresLocal,
}

impl TransferRefusal {
    pub fn message(self, dest: &Location) -> String {
        match self {
            Self::EmptySources => tr("Ничего не выделено").to_string(),
            Self::SourceNotTransferable => tr("Эти элементы нельзя перенести").to_string(),
            Self::NotAFolder => match dest {
                Location::Git(_) => tr("Git-панель не принимает файлы").to_string(),
                Location::DiskUsage(_) => tr("Анализ диска не принимает файлы").to_string(),
                Location::Downloads => tr("Страница загрузок не принимает файлы").to_string(),
                Location::Recent => tr("В «Недавние» нельзя перенести файлы").to_string(),
                _ => tr("Сюда переместить нельзя").to_string(),
            },
            Self::ReadOnlyArchive => tr("Архив только для чтения: добавлять можно в zip и tar").to_string(),
            Self::IntoItself => tr("Нельзя копировать или перемещать папку в саму себя").to_string(),
            Self::SamePlace => tr("Уже в этой папке").to_string(),
            Self::CloudUnsupported => tr("Облако не поддерживает загрузку сюда").to_string(),
            Self::TrashRequiresLocal => tr("В корзину можно удалить только локальные файлы").to_string(),
        }
    }
}

/// Keyboard modifiers active during drag-and-drop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransferMods {
    pub shift: bool,
    pub ctrl: bool,
}

/// Whether two paths are on the same local drive/volume.
///
/// Network shares (including cached Linux network mount entries) always answer
/// `false` so drops copy instead of moving. Local Unix paths compare cached
/// mount points (`fs::mount_point_of`) with zero per-file `stat`, matching
/// drop planning without I/O on the UI thread.
pub fn same_drive_fast(a: &Path, b: &Path) -> bool {
    if fs::is_network(a) || fs::is_network(b) {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::Component;
        match (a.components().next(), b.components().next()) {
            (Some(Component::Prefix(pa)), Some(Component::Prefix(pb))) => {
                pa.as_os_str().to_string_lossy().eq_ignore_ascii_case(&pb.as_os_str().to_string_lossy())
            }
            _ => false,
        }
    }
    #[cfg(not(windows))]
    {
        match (fs::mount_point_of(a), fs::mount_point_of(b)) {
            (Some(ma), Some(mb)) => ma == mb,
            _ => {
                // Fallback when the mount table is unavailable or a path is
                // relative: lexical root/first-component prefix check.
                match (a.components().next(), b.components().next()) {
                    (Some(ca), Some(cb)) => ca == cb,
                    _ => false,
                }
            }
        }
    }
}

/// Pure, zero-I/O lexical check for paths inside an archive (an ancestor
/// component carries a known archive extension).
fn looks_inside_archive(path: &Path) -> bool {
    path.ancestors().skip(1).any(|anc| {
        anc.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| fs::archive::is_archive_name(&n.to_lowercase()))
    })
}

/// Whether `dest` can act as a transfer target (e.g., F5/F6 target badge or StatusBar hint).
///
/// Pure and zero-I/O: uses `dest_loc.caps()` directly.
pub fn can_receive_transfer(dest_loc: &Location) -> bool {
    dest_loc.caps().has(LocationCaps::PASTE)
}

/// Transfer planner shared across DnD hint, `drop_files`, F5/F6, Paste, and StatusBar.
///
/// - `explicit_op`: `None` for drag-and-drop (resolves Explorer semantics using `mods`);
///   `Some(FileOp::Copy | FileOp::Move)` for F5/F6, Paste, or Shelf actions.
/// - `dest_is_archive_row`: set when hovering/dropping directly onto a known archive file row
///   on disk (whose name ends with a writable/read-only archive extension).
pub fn transfer_plan(
    explicit_op: Option<FileOp>,
    sources: &[PathBuf],
    dest: &Path,
    dest_loc: &Location,
    mods: TransferMods,
    dest_is_archive_row: bool,
) -> Result<TransferPlan, TransferRefusal> {
    if sources.is_empty() {
        return Err(TransferRefusal::EmptySources);
    }

    // Sources from app pages or raw GVfs/Trash/Recent roots cannot be transferred.
    for s in sources {
        let sloc = Location::parse(s);
        if sloc.is_page() || matches!(sloc, Location::Trash | Location::Recent | Location::Gvfs { .. }) {
            return Err(TransferRefusal::SourceNotTransferable);
        }
    }

    // Recycle Bin destination: drag-and-drop of real local items recycles them.
    // Archive entries are excluded because they have no Recycle Bin and would
    // otherwise permanently rewrite the archive without confirmation.
    if dest_loc.is_trash() {
        if explicit_op == Some(FileOp::Copy) {
            return Err(TransferRefusal::NotAFolder);
        }
        let all_local = sources
            .iter()
            .all(|s| Location::parse(s).is_on_disk() && !fs::archive::is_inside(s));
        if !all_local {
            return Err(TransferRefusal::TrashRequiresLocal);
        }
        return Ok(TransferPlan::Recycle);
    }

    // Dropping directly onto an archive file row on disk.
    if dest_is_archive_row && matches!(dest_loc, Location::Local(_)) {
        let lower = fs::display_name(dest).to_lowercase();
        if fs::archive::writable_name(&lower) {
            if sources.iter().any(|s| path_eq(s, dest) || path_starts_with(dest, s)) {
                return Err(TransferRefusal::IntoItself);
            }
            return Ok(TransferPlan::AddToArchive);
        }
        if fs::archive::is_archive_name(&lower) {
            return Err(TransferRefusal::ReadOnlyArchive);
        }
    }

    // Destination inside an archive.
    if let Location::ArchiveEntry { archive, writable, .. } = dest_loc {
        if !*writable {
            return Err(TransferRefusal::ReadOnlyArchive);
        }
        if sources.iter().any(|s| path_starts_with(archive, s)) {
            return Err(TransferRefusal::IntoItself);
        }
        return Ok(TransferPlan::AddToArchive);
    }

    // Cloud destination.
    if let Location::Cloud { .. } = dest_loc {
        let same_account = crate::cloud_vfs::drop_is_same_account(sources, dest);
        let op = match explicit_op {
            Some(op) => op,
            None => crate::cloud_vfs::drop_op(same_account, mods.shift, mods.ctrl),
        };
        if !same_account && !dest_loc.caps().has(LocationCaps::PASTE) {
            return Err(TransferRefusal::CloudUnsupported);
        }
        if sources.iter().any(|s| path_eq(s, dest) || path_starts_with(dest, s)) {
            return Err(TransferRefusal::IntoItself);
        }
        let all_here = sources.iter().all(|s| s.parent().is_some_and(|p| path_eq(p, dest)));
        if all_here && op == FileOp::Move {
            return Err(TransferRefusal::SamePlace);
        }
        return Ok(match (same_account, op) {
            (false, FileOp::Copy) => TransferPlan::Upload,
            (_, FileOp::Move) => TransferPlan::Move,
            _ => TransferPlan::Copy,
        });
    }

    // Any other non-writable destination (Home, Git, DiskUsage, Downloads, Recent, GVfs).
    if !dest_loc.caps().has(LocationCaps::PASTE) {
        return Err(TransferRefusal::NotAFolder);
    }

    // Prevent dropping/copying a folder into itself or a descendant.
    if sources.iter().any(|s| path_eq(s, dest) || path_starts_with(dest, s)) {
        return Err(TransferRefusal::IntoItself);
    }

    let any_cloud_src = sources.iter().any(|s| crate::cloud_vfs::is_cloud(s));
    let mut op = match explicit_op {
        Some(op) => op,
        None if any_cloud_src => crate::cloud_vfs::drop_op(false, mods.shift, mods.ctrl),
        None if mods.shift => FileOp::Move,
        None if mods.ctrl => FileOp::Copy,
        None if same_drive_fast(&sources[0], dest) => FileOp::Move,
        None => FileOp::Copy,
    };
    // Extraction out of an archive, or adding into an archive path, is always
    // a copy (`ops::run` forces it the same way), so Shift-drop or same-drive
    // planning must never promise Move.
    if op == FileOp::Move
        && (looks_inside_archive(dest) || sources.iter().any(|s| looks_inside_archive(s)))
    {
        op = FileOp::Copy;
    }

    // Moving items into the exact folder they already inhabit is a no-op (copy creates "- Copy").
    let all_here = sources.iter().all(|s| s.parent().is_some_and(|p| path_eq(p, dest)));
    if all_here && op == FileOp::Move {
        return Err(TransferRefusal::SamePlace);
    }

    Ok(match op {
        FileOp::Move => TransferPlan::Move,
        FileOp::Recycle => TransferPlan::Recycle,
        _ => TransferPlan::Copy,
    })
}

/// Human-readable drag preview label for a [`TransferPlan`].
pub fn plan_hint_text(plan: TransferPlan, dest: &Path) -> String {
    let dest_name = fs::display_name(dest);
    match plan {
        TransferPlan::Recycle => tr("Удалить в корзину").to_string(),
        TransferPlan::Move => trf("Переместить → {}", &[&dest_name]),
        TransferPlan::Copy | TransferPlan::AddToArchive | TransferPlan::Upload => {
            trf("Копировать → {}", &[&dest_name])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_round_trips_and_never_touches_disk() {
        let fake = PathBuf::from("/nonexistent/folderfox-location-probe-test-9999");
        let samples = Location::samples(&fake);
        // Exhaustiveness witness: adding a variant to `Location` without
        // covering it here fails compilation.
        let mut seen = [false; 11];
        for loc in &samples {
            match loc {
                Location::Local(_) => seen[0] = true,
                Location::ArchiveEntry { .. } => seen[1] = true,
                Location::Cloud { .. } => seen[2] = true,
                Location::Shell(_) => seen[3] = true,
                Location::Gvfs { .. } => seen[4] = true,
                Location::Home => seen[5] = true,
                Location::Trash => seen[6] = true,
                Location::Recent => seen[7] = true,
                Location::Downloads => seen[8] = true,
                Location::DiskUsage(_) => seen[9] = true,
                Location::Git(_) => seen[10] = true,
            }
            let path = loc.to_path();
            let parsed = Location::parse(&path);
            if matches!(loc, Location::ArchiveEntry { .. }) {
                // `parse()` is pure and must not probe the disk for archive files.
                assert!(matches!(parsed, Location::Local(_)), "parse must stay pure for {path:?}");
            } else {
                assert_eq!(parsed, *loc, "round-trip failed for {path:?}");
            }
        }
        assert!(seen.iter().all(|&x| x), "samples() must cover every Location variant");
    }

    #[test]
    fn pages_are_never_network_or_on_disk_or_recent() {
        let dir = PathBuf::from("/tmp/ff-loc-test");
        for loc in [
            Location::Home,
            Location::Trash,
            Location::Recent,
            Location::Downloads,
            Location::DiskUsage(None),
            Location::DiskUsage(Some(dir.clone())),
            Location::Git(None),
            Location::Git(Some(dir)),
        ] {
            let caps = loc.caps();
            assert!(!caps.has(LocationCaps::ON_DISK), "{loc:?} must not be ON_DISK");
            assert!(!caps.has(LocationCaps::WALK), "{loc:?} must not be WALK");
            assert!(!caps.has(LocationCaps::NETWORK), "{loc:?} must not be NETWORK");
            assert!(!caps.has(LocationCaps::CAN_RECENT), "{loc:?} must not be CAN_RECENT");
            assert!(caps.has(LocationCaps::RESTORE_AS_IS), "{loc:?} must be RESTORE_AS_IS");
            assert!(!caps.has(LocationCaps::PASTE), "{loc:?} must not accept PASTE");
            assert!(!caps.has(LocationCaps::MKDIR), "{loc:?} must not accept MKDIR");
        }
    }

    #[test]
    fn search_overlay_strips_paste_and_mkdir() {
        let loc = Location::Local(PathBuf::from("/tmp"));
        let normal = ViewCtx { loc: &loc, searching: false }.caps();
        let search = ViewCtx { loc: &loc, searching: true }.caps();
        assert!(normal.has(LocationCaps::PASTE) && normal.has(LocationCaps::MKDIR));
        assert!(!search.has(LocationCaps::PASTE) && !search.has(LocationCaps::MKDIR));
        assert!(search.has(LocationCaps::ROWS) && search.has(LocationCaps::ON_DISK));

        // Searching from Home exposes ROWS so copy/cut/delete work on real results.
        let home_search = ViewCtx { loc: &Location::Home, searching: true }.caps();
        assert!(home_search.has(LocationCaps::ROWS));
        assert!(!home_search.has(LocationCaps::PASTE) && !home_search.has(LocationCaps::MKDIR));
    }

    #[test]
    fn transfer_plan_rejects_pages_recent_gvfs_and_recycles_on_trash() {
        let src = vec![PathBuf::from("/tmp/a.txt")];
        let mods = TransferMods::default();

        // App pages, Recent, and GVfs URIs refuse transfers.
        for bad in [
            Location::Home,
            Location::Recent,
            Location::Downloads,
            Location::DiskUsage(Some(PathBuf::from("/tmp"))),
            Location::Git(Some(PathBuf::from("/tmp"))),
            Location::Gvfs { uri: PathBuf::from("network:///"), browsed: true },
            Location::Gvfs { uri: PathBuf::from("smb://nas"), browsed: true },
        ] {
            let p = bad.to_path();
            assert_eq!(
                transfer_plan(None, &src, &p, &bad, mods, false),
                Err(TransferRefusal::NotAFolder),
                "expected refusal for {bad:?}"
            );
            assert!(!can_receive_transfer(&bad), "can_receive_transfer must be false for {bad:?}");
        }

        // Trash recycles local drops, but refuses Copy and non-local drops.
        let trash = Location::Trash;
        let tp = trash.to_path();
        assert_eq!(transfer_plan(None, &src, &tp, &trash, mods, false), Ok(TransferPlan::Recycle));
        assert_eq!(
            transfer_plan(Some(FileOp::Copy), &src, &tp, &trash, mods, false),
            Err(TransferRefusal::NotAFolder)
        );
        let cloud_src = vec![PathBuf::from("cloud://acc/photo.jpg")];
        assert_eq!(
            transfer_plan(None, &cloud_src, &tp, &trash, mods, false),
            Err(TransferRefusal::TrashRequiresLocal)
        );

        // Archive entry dropped on Trash must be refused (never silently rewritten/deleted).
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("drop.zip");
        std::fs::write(&zip_path, b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        let arc_src = vec![zip_path.join("secret.txt")];
        assert_eq!(
            transfer_plan(None, &arc_src, &tp, &trash, mods, false),
            Err(TransferRefusal::TrashRequiresLocal)
        );
    }

    #[test]
    fn transfer_plan_handles_archives_self_drop_and_same_folder() {
        let src = vec![PathBuf::from("/tmp/dir/a.txt")];
        let mods = TransferMods::default();

        // Read-only 7z archive entry refuses; writable zip accepts AddToArchive.
        let ro = Location::ArchiveEntry { archive: PathBuf::from("/tmp/a.7z"), inner: String::new(), writable: false };
        assert_eq!(
            transfer_plan(Some(FileOp::Copy), &src, &ro.to_path(), &ro, mods, false),
            Err(TransferRefusal::ReadOnlyArchive)
        );
        let rw = Location::ArchiveEntry { archive: PathBuf::from("/tmp/a.zip"), inner: String::new(), writable: true };
        assert_eq!(
            transfer_plan(Some(FileOp::Move), &src, &rw.to_path(), &rw, mods, false),
            Ok(TransferPlan::AddToArchive)
        );

        // Moving folder into its descendant is refused.
        let folder = vec![PathBuf::from("/tmp/dir")];
        let sub = Location::Local(PathBuf::from("/tmp/dir/sub"));
        assert_eq!(
            transfer_plan(Some(FileOp::Move), &folder, &sub.to_path(), &sub, mods, false),
            Err(TransferRefusal::IntoItself)
        );

        // Moving file into its own parent is SamePlace; copying creates a copy.
        let parent = Location::Local(PathBuf::from("/tmp/dir"));
        assert_eq!(
            transfer_plan(Some(FileOp::Move), &src, &parent.to_path(), &parent, mods, false),
            Err(TransferRefusal::SamePlace)
        );
        assert_eq!(
            transfer_plan(Some(FileOp::Copy), &src, &parent.to_path(), &parent, mods, false),
            Ok(TransferPlan::Copy)
        );
    }

    #[test]
    fn archive_source_drop_forces_copy_even_with_shift() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("drop.zip");
        std::fs::write(&zip_path, b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        let entry = zip_path.join("secret.txt");
        let dest = tmp.path().join("out");
        let dest_loc = Location::Local(dest.clone());
        let shift = TransferMods { shift: true, ctrl: false };

        assert_eq!(
            transfer_plan(None, std::slice::from_ref(&entry), &dest, &dest_loc, shift, false),
            Ok(TransferPlan::Copy)
        );
        assert_eq!(
            transfer_plan(Some(FileOp::Move), std::slice::from_ref(&entry), &dest, &dest_loc, shift, false),
            Ok(TransferPlan::Copy)
        );
        let normal = tmp.path().join("a.txt");
        assert_eq!(
            transfer_plan(None, &[normal.clone()], &dest, &dest_loc, shift, false),
            Ok(TransferPlan::Move)
        );
        let into = zip_path.join("sub");
        let into_loc = Location::Local(into.clone());
        assert_eq!(
            transfer_plan(None, &[normal], &into, &into_loc, shift, false),
            Ok(TransferPlan::Copy)
        );
    }

    #[test]
    fn probe_detects_real_zip_archive() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("pack.zip");
        std::fs::write(&zip_path, b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        let inner = zip_path.join("nested");
        assert!(matches!(Location::parse(&inner), Location::Local(_)));
        let probed = Location::probe(&inner);
        assert_eq!(
            probed,
            Location::ArchiveEntry { archive: zip_path, inner: "nested".into(), writable: true }
        );
        assert!(probed.caps().has(LocationCaps::PASTE));
    }

    /// Anti-regression guard: prevents new modules (and already-migrated modules)
    /// from re-introducing scattered virtual-path predicate calls outside
    /// `Location::parse()` / `LocationCaps`.
    ///
    /// When a legacy file removes its last raw predicate call, remove it from
    /// `LEGACY_ALLOWLIST` so the debt counter only ever shrinks.
    #[test]
    fn no_new_files_call_legacy_virtual_path_predicates() {
        const PATTERNS: &[&str] = &[
            "fs::is_home(",
            "fs::is_shell_path(",
            "gvfs::is_uri(",
            "trash::is_trash(",
            "recent_files::is_recent(",
            "disk_usage::is_page(",
            "downloads_ui::is_page(",
            "git_ui::is_page(",
        ];
        // Defining modules ONLY (`gvfs.rs` defines `is_uri` in terms of page helpers;
        // `location.rs` is the single parser). Every other module in `src/` MUST use
        // `crate::location::Location` / `LocationCaps`.
        const LEGACY_ALLOWLIST: &[&str] = &[
            "src/gvfs.rs",
            "src/location.rs",
        ];

        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().and_then(|s| s.to_str()) == Some("rs") {
                    out.push(p);
                }
            }
        }

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        walk(&root.join("src"), &mut files);
        files.sort();

        let mut offenders = Vec::new();
        let mut present = Vec::new();
        for file in files {
            let rel = file.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            let text = std::fs::read_to_string(&file).unwrap();
            let hits: Vec<&str> = PATTERNS.iter().copied().filter(|pat| text.contains(pat)).collect();
            if !hits.is_empty() {
                present.push(rel.clone());
                if !LEGACY_ALLOWLIST.contains(&rel.as_str()) {
                    offenders.push(format!("{rel}: {hits:?}"));
                }
            }
        }

        assert!(
            offenders.is_empty(),
            "New/migrated files must use `crate::location::Location` / `LocationCaps` instead of raw virtual-path predicates:\n{}",
            offenders.join("\n")
        );
        let stale: Vec<&str> =
            LEGACY_ALLOWLIST.iter().copied().filter(|a| !present.iter().any(|p| p == a)).collect();
        assert!(
            stale.is_empty(),
            "Remove fully migrated files from LEGACY_ALLOWLIST so the guard tightens: {stale:?}"
        );
    }
}
