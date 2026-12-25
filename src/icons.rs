//! Native shell icons. `SHGetFileInfoW` runs on background threads, the HICON
//! is converted to a BGRA bitmap and cached as a GPUI `RenderImage`.
//!
//! Most files share an icon per extension (looked up without touching the
//! disk); executables, shortcuts and icon files are looked up per path.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gpui_kit::component::{Icon, IconName};
use gpui_kit::*;

use crate::fs::Entry;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum IconKey {
    Folder,
    Ext(String),
    /// A real path: per-file icons, drives and special folders.
    Path(PathBuf),
}

/// Extensions whose icon depends on the file itself.
const PER_FILE: &[&str] = &["exe", "ico", "lnk", "url", "cur", "ani", "scr", "msc", "appref-ms"];

/// The icon of a cloud item: never a per-path key.
fn cloud_key(is_dir: bool, ext: &str) -> IconKey {
    if is_dir { IconKey::Folder } else { IconKey::Ext(ext.to_string()) }
}

pub fn key_for(dir: &Path, entry: &Entry) -> IconKey {
    // Cloud locations are not file system paths: the shell would show a web
    // globe and freedesktop lookups would stat a path that does not exist.
    if crate::cloud_vfs::is_cloud(dir) || entry.full().is_some_and(|f| crate::cloud_vfs::is_cloud(f)) {
        return cloud_key(entry.is_dir, &entry.ext);
    }
    if entry.is_dir {
        // Home, Downloads and other well-known folders get their own theme icons.
        if crate::icon_theme::freedesktop_active() {
            let full = dir.join(&entry.name);
            if crate::icon_theme::special_folder(&full).is_some() {
                return IconKey::Path(full);
            }
        }
        IconKey::Folder
    } else if PER_FILE.contains(&entry.ext.as_str()) {
        IconKey::Path(dir.join(&entry.name))
    } else {
        IconKey::Ext(entry.ext.clone())
    }
}

/// Per-file icons are kept for this many paths at most; then the per-path
/// part of the cache is dropped and refilled on demand. Dropped images are
/// not freed from the GPU atlas, so the limit is generous.
const MAX_PATH_ICONS: usize = 20_000;

type Loaded = (IconKey, Option<Arc<RenderImage>>);

/// A freedesktop theme icon: key plus the logical size bucket.
type PackKey = (IconKey, u32);
type PackLoaded = (PackKey, u64, Option<Arc<RenderImage>>);

const PACK_BUCKETS: [u32; 9] = [16, 24, 32, 48, 64, 96, 128, 192, 256];

const MAX_PACK_ICONS: usize = 8192;
const MAX_PACK_PENDING: usize = 512;

fn pack_bucket(px: f32) -> u32 {
    PACK_BUCKETS.into_iter().find(|b| px <= *b as f32).unwrap_or(256)
}

pub struct IconCache {
    map: HashMap<IconKey, Option<Arc<RenderImage>>>,
    pending: HashSet<IconKey>,
    /// Lane 0: folders and extensions (no disk access, fast).
    /// Lane 1: real paths, which may hit slow or offline drives.
    lanes: [Option<std::sync::mpsc::Sender<IconKey>>; 2],
    path_icons: usize,
    /// Icons of the active freedesktop theme (see `icon_theme`); `None` = not found.
    pack: HashMap<PackKey, Option<Arc<RenderImage>>>,
    pack_pending: HashSet<PackKey>,
    pack_tx: Option<std::sync::mpsc::SyncSender<(PackKey, u64)>>,
    pack_theme_gen: u64,
    pack_gen: u64,
}

/// Last published cache entry counts for diagnostics (`report.rs`).
static ICON_STATS: Mutex<(usize, usize)> = Mutex::new((0, 0));

struct GlobalIcons(Entity<IconCache>);
impl Global for GlobalIcons {}

impl IconCache {
    pub fn init(cx: &mut App) {
        let (done_tx, mut done_rx) = futures::channel::mpsc::unbounded::<Loaded>();
        let (pack_done_tx, mut pack_done_rx) = futures::channel::mpsc::unbounded::<PackLoaded>();
        let lanes = if imp::SUPPORTED {
            [spawn_lane(0, done_tx.clone()), spawn_lane(1, done_tx)]
        } else {
            [None, None]
        };
        let cache = cx.new(|_| IconCache {
            map: HashMap::new(),
            pending: HashSet::new(),
            lanes,
            path_icons: 0,
            pack: HashMap::new(),
            pack_pending: HashSet::new(),
            pack_tx: spawn_pack_loader(pack_done_tx),
            pack_theme_gen: crate::icon_theme::generation(),
            pack_gen: 1,
        });

        let weak = cache.downgrade();
        cx.spawn(async move |cx| {
            use futures::StreamExt as _;
            while let Some(first) = pack_done_rx.next().await {
                let mut batch = vec![first];
                while let Ok(more) = pack_done_rx.try_recv() {
                    batch.push(more);
                }
                let updated = weak.update(cx, |cache, cx| {
                    for (key, generation, image) in batch {
                        if generation == cache.pack_gen {
                            cache.pack_pending.remove(&key);
                            if let Some(Some(old)) = cache.pack.insert(key, image) {
                                cx.drop_image(old, None);
                            }
                        } else if let Some(img) = image {
                            cx.drop_image(img, None);
                        }
                    }
                    if cache.pack.len() > MAX_PACK_ICONS {
                        let mut dropped = Vec::new();
                        for (_, img) in cache.pack.drain() {
                            if let Some(img) = img {
                                dropped.push(img);
                            }
                        }
                        for img in dropped {
                            cx.drop_image(img, None);
                        }
                    }
                    cache.publish_stats();
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Apply finished icons in batches, one notify per batch.
        let weak = cache.downgrade();
        cx.spawn(async move |cx| {
            use futures::StreamExt as _;
            while let Some(first) = done_rx.next().await {
                let mut batch = vec![first];
                while let Ok(more) = done_rx.try_recv() {
                    batch.push(more);
                }
                let updated = weak.update(cx, |cache, cx| {
                    for (key, image) in batch {
                        cache.pending.remove(&key);
                        if matches!(key, IconKey::Path(_)) {
                            cache.path_icons += 1;
                        }
                        if let Some(Some(old)) = cache.map.insert(key, image) {
                            cx.drop_image(old, None);
                        }
                    }
                    if cache.path_icons > MAX_PATH_ICONS {
                        let mut dropped = Vec::new();
                        cache.map.retain(|k, v| {
                            if matches!(k, IconKey::Path(_)) {
                                if let Some(img) = v.take() {
                                    dropped.push(img);
                                }
                                false
                            } else {
                                true
                            }
                        });
                        for img in dropped {
                            cx.drop_image(img, None);
                        }
                        cache.path_icons = 0;
                    }
                    cache.publish_stats();
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.set_global(GlobalIcons(cache));
    }

    pub fn global(cx: &App) -> Entity<IconCache> {
        cx.global::<GlobalIcons>().0.clone()
    }

    /// Returns the icon if it is loaded; otherwise queues it and returns None.
    /// Observers of the cache are notified when new icons arrive.
    pub fn get(&mut self, key: IconKey, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        self.get_sized(key, 16., cx)
    }

    /// Like `get`, for an icon drawn `px` logical pixels wide (the size only
    /// matters for freedesktop themes, which have per-size files).
    pub fn get_sized(&mut self, key: IconKey, px: f32, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        for img in crate::icon_theme::take_retired_images() {
            cx.drop_image(img, None);
        }
        if crate::icon_theme::freedesktop_active() {
            match self.pack_get(&key, px, cx) {
                PackState::Loading => return None,
                PackState::Ready(img) => return Some(img),
                PackState::Missing => {}
            }
        }
        // Custom user icon packs take priority for folders and extensions (decoded off the UI thread).
        let custom_req = match &key {
            IconKey::Folder => Some((true, String::new())),
            IconKey::Ext(ext) => Some((false, ext.clone())),
            IconKey::Path(_) => None,
        };
        if let Some((is_dir, ext)) = custom_req {
            match crate::icon_theme::lookup_nonblocking(is_dir, &ext) {
                crate::icon_theme::PackLookup::Hit(img) => return Some(img),
                crate::icon_theme::PackLookup::Miss => {}
                crate::icon_theme::PackLookup::NeedsLoad => {
                    cx.spawn(async move |this, cx| {
                        let loaded = cx
                            .background_spawn(async move { crate::icon_theme::load_custom_key(is_dir, &ext) })
                            .await;
                        if loaded {
                            let _ = this.update(cx, |_, cx| cx.notify());
                        }
                    })
                    .detach();
                    return None;
                }
            }
        }
        if let Some(icon) = self.map.get(&key) {
            return icon.clone();
        }
        let lane = if matches!(key, IconKey::Path(_)) { 1 } else { 0 };
        if let Some(tx) = self.lanes[lane].as_ref()
            && self.pending.insert(key.clone())
            && tx.send(key.clone()).is_err()
        {
            self.pending.remove(&key);
        }
        None
    }

    fn pack_get(&mut self, key: &IconKey, px: f32, cx: &mut Context<Self>) -> PackState {
        let theme_gen = crate::icon_theme::generation();
        if theme_gen != self.pack_theme_gen {
            self.pack_theme_gen = theme_gen;
            self.pack_gen = self.pack_gen.wrapping_add(1);
            for (_, img) in self.pack.drain() {
                if let Some(img) = img {
                    cx.drop_image(img, None);
                }
            }
            self.pack_pending.clear();
            self.publish_stats();
        }
        let pk = (key.clone(), pack_bucket(px * crate::ui::dpi()));
        if let Some(found) = self.pack.get(&pk) {
            return match found {
                Some(img) => PackState::Ready(img.clone()),
                None => PackState::Missing,
            };
        }
        if let Some(tx) = self.pack_tx.as_ref() {
            if self.pack_pending.contains(&pk) {
                return PackState::Loading;
            }
            if self.pack_pending.len() >= MAX_PACK_PENDING {
                return PackState::Loading;
            }
            if tx.try_send((pk.clone(), self.pack_gen)).is_ok() {
                self.pack_pending.insert(pk);
                return PackState::Loading;
            }
        }
        PackState::Missing
    }

    pub fn clear_cache(&mut self, cx: &mut Context<Self>) {
        self.pack_gen = self.pack_gen.wrapping_add(1);
        for (_, img) in self.pack.drain() {
            if let Some(img) = img {
                cx.drop_image(img, None);
            }
        }
        self.pack_pending.clear();
        for (_, img) in self.map.drain() {
            if let Some(img) = img {
                cx.drop_image(img, None);
            }
        }
        self.pending.clear();
        self.path_icons = 0;
        self.publish_stats();
    }

    /// Pure read-only snapshot of cached icons: `(shell_entries, pack_entries)`.
    pub fn stats(&self) -> (usize, usize) {
        (self.map.len(), self.pack.len())
    }

    /// Process-wide snapshot of the last known icon cache entry counts.
    pub fn memory_stats() -> (usize, usize) {
        *ICON_STATS.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish_stats(&self) {
        let stats = self.stats();
        *ICON_STATS.lock().unwrap_or_else(|e| e.into_inner()) = stats;
    }
}

enum PackState {
    Loading,
    Ready(Arc<RenderImage>),
    Missing,
}

/// Background thread that finds and rasterises freedesktop theme icons.
fn spawn_pack_loader(
    done: futures::channel::mpsc::UnboundedSender<PackLoaded>,
) -> Option<std::sync::mpsc::SyncSender<(PackKey, u64)>> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<(PackKey, u64)>(MAX_PACK_PENDING * 2);
    std::thread::Builder::new()
        .name("folderfox-icon-theme".into())
        .spawn(move || {
            let mut loader = crate::icon_theme::Loader::new();
            for ((key, bucket), generation) in rx {
                let image = loader.load(&key, bucket).and_then(to_render_image);
                if done.unbounded_send(((key, bucket), generation, image)).is_err() {
                    break;
                }
            }
        })
        .ok()?;
    Some(tx)
}

/// A loader thread with its own single-threaded COM apartment, as the shell
/// expects for SHGetFileInfo and icon handlers.
fn spawn_lane(
    lane: usize,
    done: futures::channel::mpsc::UnboundedSender<Loaded>,
) -> Option<std::sync::mpsc::Sender<IconKey>> {
    let (tx, rx) = std::sync::mpsc::channel::<IconKey>();
    std::thread::Builder::new()
        .name(format!("folderfox-icons-{lane}"))
        .spawn(move || {
            imp::init_thread();
            for key in rx {
                let image = imp::load(&key).and_then(to_render_image);
                if done.unbounded_send((key, image)).is_err() {
                    break;
                }
            }
        })
        .ok()?;
    Some(tx)
}

fn to_render_image((width, height, bgra): (u32, u32, Vec<u8>)) -> Option<Arc<RenderImage>> {
    // GPUI stores frames as BGRA, which is exactly what GetDIBits returns.
    let buffer = image::RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

/// The native icon for `key`, or the Lucide `fallback` until it loads.
/// `icon` at a fixed size in pixels (not scaled with the interface).
pub fn icon_sized(key: IconKey, fallback: IconName, color: Hsla, size: Pixels, cx: &mut App) -> AnyElement {
    let cache = IconCache::global(cx);
    match cache.update(cx, |cache, cx| cache.get_sized(key, f32::from(size), cx)) {
        Some(image) => img(image).size(size).flex_shrink_0().into_any_element(),
        None => Icon::new(fallback).size(size).text_color(color).into_any_element(),
    }
}

/// The icon of the active freedesktop theme for tiles and grid cells, if one
/// is in use and loaded; callers draw their own fallback otherwise.
pub fn pack_icon(key: IconKey, size: Pixels, cx: &mut App) -> Option<AnyElement> {
    if !crate::icon_theme::freedesktop_active() {
        return None;
    }
    let cache = IconCache::global(cx);
    let image = cache.update(cx, |cache, cx| cache.get_sized(key, f32::from(size), cx))?;
    Some(img(image).size(size).flex_shrink_0().into_any_element())
}

pub fn icon(key: IconKey, fallback: IconName, color: Hsla, cx: &mut App) -> AnyElement {
    let cache = IconCache::global(cx);
    match cache.update(cx, |cache, cx| cache.get(key, cx)) {
        Some(image) => img(image).size_4().flex_shrink_0().into_any_element(),
        None => Icon::new(fallback).size_4().text_color(color).into_any_element(),
    }
}

#[cfg(windows)]
mod imp {
    use super::IconKey;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
    };
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
    };
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::UI::Shell::{
        SHFILEINFOW, SHGFI_FLAGS, SHGFI_ICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES,
        SHGetFileInfoW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
    use windows::core::PCWSTR;

    pub const SUPPORTED: bool = true;

    /// The shell wants a single-threaded COM apartment on the calling thread.
    pub fn init_thread() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
    }

    pub fn load(key: &IconKey) -> Option<(u32, u32, Vec<u8>)> {
        let (name, attrs, extra): (std::ffi::OsString, FILE_FLAGS_AND_ATTRIBUTES, SHGFI_FLAGS) =
            match key {
                IconKey::Folder => ("folder".into(), FILE_ATTRIBUTE_DIRECTORY, SHGFI_USEFILEATTRIBUTES),
                IconKey::Ext(ext) => {
                    (format!("file.{ext}").into(), FILE_ATTRIBUTE_NORMAL, SHGFI_USEFILEATTRIBUTES)
                }
                IconKey::Path(path)
                    if matches!(crate::location::Location::parse(path), crate::location::Location::Shell(_)) =>
                {
                    return load_shell(path);
                }
                IconKey::Path(path) => (path.as_os_str().into(), FILE_FLAGS_AND_ATTRIBUTES(0), SHGFI_FLAGS(0)),
            };
        let wide: Vec<u16> = name.encode_wide().chain(Some(0)).collect();
        let mut info = SHFILEINFOW::default();
        let ok = unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                attrs,
                Some(&mut info),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_SMALLICON | extra,
            )
        };
        if ok == 0 || info.hIcon.is_invalid() {
            return None;
        }
        let result = unsafe { icon_to_bgra(info.hIcon) };
        unsafe {
            let _ = DestroyIcon(info.hIcon);
        }
        result
    }

    /// Icons of shell items (phones) through their PIDL.
    fn load_shell(path: &std::path::Path) -> Option<(u32, u32, Vec<u8>)> {
        use windows::Win32::UI::Shell::SHGFI_PIDL;
        unsafe {
            let pidl = crate::winutil::OwnedPidl::from_raw(crate::fs::shell_pidl(path).ok()?)?;
            let mut info = SHFILEINFOW::default();
            let ok = SHGetFileInfoW(
                PCWSTR(pidl.as_ptr() as *const u16),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut info),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_SMALLICON | SHGFI_PIDL,
            );
            if ok == 0 || info.hIcon.is_invalid() {
                return None;
            }
            let result = icon_to_bgra(info.hIcon);
            let _ = DestroyIcon(info.hIcon);
            result
        }
    }

    unsafe fn icon_to_bgra(icon: HICON) -> Option<(u32, u32, Vec<u8>)> {
        unsafe {
            let mut ii = ICONINFO::default();
            GetIconInfo(icon, &mut ii).ok()?;
            let result = bitmaps_to_bgra(ii.hbmColor, ii.hbmMask);
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
            }
            if !ii.hbmMask.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
            }
            result
        }
    }

    unsafe fn bitmaps_to_bgra(color: HBITMAP, mask: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
        if color.is_invalid() {
            return None; // monochrome icon, rare; use the fallback
        }
        unsafe {
            let mut bm = BITMAP::default();
            let got = GetObjectW(
                HGDIOBJ(color.0),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut BITMAP as *mut c_void),
            );
            if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 || bm.bmWidth > 4096 || bm.bmHeight > 4096 {
                return None;
            }
            let (w, h) = (bm.bmWidth, bm.bmHeight);
            let len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let read = |bitmap: HBITMAP| -> Option<Vec<u8>> {
                let mut bi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w,
                        biHeight: -h, // top-down rows
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut px = vec![0u8; len];
                let lines = GetDIBits(
                    dc,
                    bitmap,
                    0,
                    h as u32,
                    Some(px.as_mut_ptr() as *mut c_void),
                    &mut bi,
                    DIB_RGB_COLORS,
                );
                (lines != 0).then_some(px)
            };
            let mut px = read(color);
            // Old icons have no alpha channel: derive it from the AND mask.
            if let Some(px) = px.as_mut()
                && px.as_chunks::<4>().0.iter().all(|p| p[3] == 0)
            {
                match (!mask.is_invalid()).then(|| read(mask)).flatten() {
                    Some(m) => {
                        for (p, m) in px.as_chunks_mut::<4>().0.iter_mut().zip(m.as_chunks::<4>().0.iter()) {
                            p[3] = if m[0] == 0 { 255 } else { 0 };
                        }
                    }
                    None => px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255),
                }
            }
            let _ = DeleteDC(dc);
            px.map(|px| (w as u32, h as u32, px))
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::IconKey;

    pub const SUPPORTED: bool = false;

    pub fn init_thread() {}

    pub fn load(_: &IconKey) -> Option<(u32, u32, Vec<u8>)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn cloud_items_never_get_a_path_key() {
        assert_eq!(cloud_key(true, ""), IconKey::Folder);
        assert_eq!(cloud_key(false, "exe"), IconKey::Ext("exe".into()));
        assert_eq!(cloud_key(false, "jpg"), IconKey::Ext("jpg".into()));
        let mut e = Entry::new("setup.exe".into(), false, false, 1, None);
        e.ext = "exe".into();
        assert_eq!(key_for(Path::new("cloud://acc/tel"), &e), IconKey::Ext("exe".into()));
        let d = Entry::new("DCIM".into(), true, false, 0, None);
        assert_eq!(key_for(Path::new("cloud://acc/tel"), &d), IconKey::Folder);
    }
}
