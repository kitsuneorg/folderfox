//! Icon packs. The `icon_pack` setting holds one of:
//! - `""`: the platform default (system theme on Linux, built-in elsewhere);
//! - `"builtin"`: the built-in icons;
//! - `"system"`: the desktop's current freedesktop icon theme (Linux);
//! - `"theme:<id>"`: an installed freedesktop theme (see `icon_fd`);
//! - anything else: a legacy folder pack inside `<config>/FolderFox/themes/<pack>/icons/`
//!   (supports `.svg` rendered via `resvg`, `.png`, and `.ico`).
//!
//! File naming convention for legacy folder packs:
//! - `folder.svg` / `folder.png` — default folder icon
//! - `<ext>.svg` / `<ext>.png` (e.g. `pdf.svg`, `rs.svg`, `zip.svg`) — per-extension icon
//! - `file.svg` / `file.png` — generic file fallback

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::RenderImage;

use crate::icon_fd;
use crate::icons::IconKey;

/// What the `icon_pack` setting resolves to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    Builtin,
    System,
    Theme(String),
    Folder(String),
}

pub fn parse_setting(s: &str) -> Mode {
    match s.trim() {
        "" if cfg!(all(unix, not(target_os = "macos"))) => Mode::System,
        "" | "builtin" => Mode::Builtin,
        "system" => Mode::System,
        t => match t.strip_prefix("theme:") {
            Some(id) if !id.is_empty() => Mode::Theme(id.to_string()),
            _ => Mode::Folder(t.to_string()),
        },
    }
}

/// The setting value as stored once the default is spelled out, so the
/// settings list can tell which button is selected.
pub fn canonical_setting(s: &str) -> String {
    match parse_setting(s) {
        Mode::Builtin => "builtin".into(),
        Mode::System => "system".into(),
        Mode::Theme(id) => format!("theme:{id}"),
        Mode::Folder(f) => f,
    }
}

static MODE: Mutex<Mode> = Mutex::new(Mode::Builtin);
/// Bumped whenever the active mode changes or themes are rescanned; caches
/// of rendered icons compare it to know they are stale.
static GENERATION: AtomicU64 = AtomicU64::new(1);

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// True while a freedesktop theme (system or named) supplies the icons.
pub fn freedesktop_active() -> bool {
    matches!(*MODE.lock().unwrap_or_else(|e| e.into_inner()), Mode::System | Mode::Theme(_))
}

/// Re-reads installed themes and the desktop setting.
pub fn rescan() {
    *THEMES.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let current = GENERATION.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let retired = {
        let mut g = ACTIVE_PACK.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_some_and(|cache| cache.dir.is_dir()) {
            let cache = g.as_mut().unwrap();
            let old_gen = cache.generation;
            cache.generation = current;
            let images = std::mem::take(&mut cache.images);
            cache.loading.clear();
            Some(PackCache {
                name: cache.name.clone(),
                dir: cache.dir.clone(),
                images,
                loading: std::collections::HashSet::new(),
                generation: old_gen,
            })
        } else {
            g.take()
        }
    };
    retire_pack(retired);
}

static THEMES: Mutex<Option<Vec<icon_fd::ThemeInfo>>> = Mutex::new(None);

/// Installed freedesktop themes, scanned once and cached until `rescan`.
pub fn installed_themes() -> Vec<icon_fd::ThemeInfo> {
    let mut g = THEMES.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(|| icon_fd::list_themes(&icon_fd::icon_roots())).clone()
}

/// The folder where users drop icon packs (`~/.local/share/icons`).
pub fn user_icons_dir() -> Option<PathBuf> {
    icon_fd::data_home().map(|d| d.join("icons"))
}

/// Icon name for well-known folders (home, Downloads, ...); cheap after the first call.
pub fn special_folder(path: &Path) -> Option<&'static str> {
    static DIRS: OnceLock<icon_fd::SpecialDirs> = OnceLock::new();
    DIRS.get_or_init(icon_fd::SpecialDirs::load).name_of(path)
}

/// Resolves and rasterises icons for the active freedesktop theme. It owns
/// disk caches, so it lives on one background thread.
pub struct Loader {
    generation: u64,
    resolver: icon_fd::Resolver,
    theme: String,
    mime: icon_fd::MimeDb,
    specials: icon_fd::SpecialDirs,
    /// Set for preview loaders: the theme to show instead of the active one
    /// (`Some(None)` = the desktop's current theme).
    fixed_theme: Option<Option<String>>,
}

impl Loader {
    pub fn new() -> Loader {
        Loader::with_fixed(None)
    }

    /// A loader for the settings preview of `theme` (`None` = system theme),
    /// independent of the active icon pack.
    fn for_preview(theme: Option<String>) -> Loader {
        Loader::with_fixed(Some(theme))
    }

    fn with_fixed(fixed_theme: Option<Option<String>>) -> Loader {
        let mut l = Loader {
            fixed_theme,
            generation: 0,
            resolver: icon_fd::Resolver::new(Vec::new(), Vec::new()),
            theme: String::new(),
            mime: icon_fd::MimeDb::default(),
            specials: icon_fd::SpecialDirs::default(),
        };
        l.reset();
        l
    }

    fn reset(&mut self) {
        self.generation = generation();
        self.resolver = icon_fd::Resolver::system();
        let mode = match &self.fixed_theme {
            Some(Some(id)) => Mode::Theme(id.clone()),
            Some(None) => Mode::System,
            None => MODE.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        };
        self.theme = match mode {
            Mode::Theme(id) => id,
            _ => icon_fd::detect_system_theme().unwrap_or_else(|| "hicolor".into()),
        };
        self.mime = icon_fd::MimeDb::load(&icon_fd::data_dirs());
        self.specials = icon_fd::SpecialDirs::load();
    }

    fn mime_of_ext(&self, ext: &str) -> String {
        let ext = ext.to_ascii_lowercase();
        self.mime
            .mime_for_ext(&ext)
            .map(str::to_string)
            .or_else(|| crate::apps::ext_mime(&ext).map(str::to_string))
            .unwrap_or_else(|| "application/octet-stream".into())
    }

    /// Premultiplied BGRA pixels of the icon for `key`, `logical` px wide
    /// (rendered at twice that for sharpness on scaled displays).
    pub fn load(&mut self, key: &IconKey, logical: u32) -> Option<(u32, u32, Vec<u8>)> {
        if self.generation != generation() {
            self.reset();
        }
        let names = match key {
            IconKey::Folder => icon_fd::folder_icon_names(None),
            IconKey::Ext(ext) => {
                let mime = self.mime_of_ext(ext);
                icon_fd::mime_icon_names(&mime, self.mime.generic_icon(&mime))
            }
            IconKey::Path(p) => {
                if p.is_dir() {
                    icon_fd::folder_icon_names(self.specials.name_of(p))
                } else if p.exists() {
                    let mime = self.mime_of_ext(p.extension().and_then(|e| e.to_str()).unwrap_or(""));
                    icon_fd::mime_icon_names(&mime, self.mime.generic_icon(&mime))
                } else {
                    return None;
                }
            }
        };
        self.load_names(&names, logical)
    }

    fn load_names(&mut self, names: &[String], logical: u32) -> Option<(u32, u32, Vec<u8>)> {
        let file = self.resolver.find(&self.theme, names, logical, 2)?;
        icon_fd::render_icon(&file, logical * 2)
    }

    /// Icon names for one preview sample.
    fn sample_names(&self, s: &Sample) -> Vec<String> {
        if s.is_dir {
            icon_fd::folder_icon_names(s.special)
        } else {
            let mime = self.mime_of_ext(s.ext);
            icon_fd::mime_icon_names(&mime, self.mime.generic_icon(&mime))
        }
    }
}

/// The icon of an application for menus: `icon` is the name or file from its
/// desktop entry; on Windows the program or picture that holds the icon.
pub fn app_icon(icon: &str) -> Option<Arc<RenderImage>> {
    const SIZE: u32 = 16;
    #[cfg(windows)]
    let bitmap = {
        let path = PathBuf::from(icon);
        let wait = std::time::Duration::from_millis(400);
        folderfox_win::sta::call(wait, wait, move |_| crate::preview::shell_icon(&path, SIZE * 2)).ok().flatten()
    };
    #[cfg(not(windows))]
    let bitmap = if Path::new(icon).is_absolute() {
        icon_fd::render_icon(Path::new(icon), SIZE * 2)
    } else {
        // Reading the theme's index takes a moment: once for all menus.
        static LOADER: Mutex<Option<Loader>> = Mutex::new(None);
        let mut loader = LOADER.lock().unwrap_or_else(|e| e.into_inner());
        let loader = loader.get_or_insert_with(|| Loader::for_preview(None));
        // Some entries name the file: "app.png".
        let stem = icon.strip_suffix(".png").or_else(|| icon.strip_suffix(".svg")).unwrap_or(icon);
        loader.load_names(&[stem.to_string()], SIZE)
    };
    bitmap.and_then(bgra_image)
}

/// One icon shown in the settings preview of an icon pack.
pub struct Sample {
    pub is_dir: bool,
    /// Freedesktop name of a well-known folder (home, downloads).
    pub special: Option<&'static str>,
    /// A representative extension of the file kind (empty for folders).
    pub ext: &'static str,
}

/// Folder, home, downloads, image, video, audio, archive, PDF, text, code, executable.
pub const SAMPLES: [Sample; 11] = [
    Sample { is_dir: true, special: None, ext: "" },
    Sample { is_dir: true, special: Some("user-home"), ext: "" },
    Sample { is_dir: true, special: Some("folder-download"), ext: "" },
    Sample { is_dir: false, special: None, ext: "png" },
    Sample { is_dir: false, special: None, ext: "mp4" },
    Sample { is_dir: false, special: None, ext: "mp3" },
    Sample { is_dir: false, special: None, ext: "zip" },
    Sample { is_dir: false, special: None, ext: "pdf" },
    Sample { is_dir: false, special: None, ext: "txt" },
    Sample { is_dir: false, special: None, ext: "rs" },
    Sample { is_dir: false, special: None, ext: "sh" },
];

/// File stems a legacy folder pack is searched for, best first.
pub fn legacy_stems(s: &Sample) -> Vec<String> {
    if s.is_dir {
        vec!["folder".into()]
    } else if s.ext.is_empty() {
        vec!["file".into()]
    } else {
        vec![s.ext.to_ascii_lowercase(), "file".into()]
    }
}

fn bgra_image((w, h, bgra): (u32, u32, Vec<u8>)) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(w, h, bgra)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

/// Rasterises the `SAMPLES` of the pack named by `setting`, without touching
/// the active pack. Blocking (disk, SVG): call from a background thread.
/// `None` entries have no icon in that pack (and every entry for the
/// built-in pack, whose icons are drawn by the UI itself).
pub fn preview_images(setting: &str, logical: u32) -> Vec<Option<Arc<RenderImage>>> {
    match parse_setting(setting) {
        Mode::Builtin => SAMPLES.iter().map(|_| None).collect(),
        Mode::System | Mode::Theme(_) => {
            let theme = match parse_setting(setting) {
                Mode::Theme(id) => Some(id),
                _ => None,
            };
            let mut loader = Loader::for_preview(theme);
            SAMPLES
                .iter()
                .map(|s| {
                    let names = loader.sample_names(s);
                    loader.load_names(&names, logical).and_then(bgra_image)
                })
                .collect()
        }
        Mode::Folder(name) => {
            let dir = icons_dir().map(|d| d.join(&name).join("icons"));
            SAMPLES
                .iter()
                .map(|s| {
                    let dir = dir.as_ref()?;
                    legacy_stems(s).iter().find_map(|stem| load_icon_from_dir(dir, stem))
                })
                .collect()
        }
    }
}

static ACTIVE_PACK: Mutex<Option<PackCache>> = Mutex::new(None);

struct PackCache {
    name: String,
    dir: PathBuf,
    /// Generation of the active cache this entry was created/reset at.
    generation: u64,
    /// lowercase stem ("folder", "pdf", "file") -> decoded BGRA GPUI RenderImage
    images: HashMap<String, Option<Arc<RenderImage>>>,
    loading: std::collections::HashSet<String>,
}

pub enum PackLookup {
    Hit(Arc<RenderImage>),
    Miss,
    NeedsLoad,
}

/// Base directory for theme & icon packs (`<config>/FolderFox/themes/`).
pub fn icons_dir() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("themes"))
}

/// Lists available icon pack folder names under `<config>/FolderFox/themes/`.
pub fn list_packs() -> Vec<String> {
    let Some(base) = crate::util::config_dir().map(|d| d.join("themes")) else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.join("icons").is_dir()
            && let Some(n) = p.file_name().and_then(|s| s.to_str())
        {
            out.push(n.to_string());
        }
    }
    out.sort();
    out
}

/// Applies the `icon_pack` setting. Cheap when nothing changed.
pub fn set_active(setting: &str) {
    let mode = parse_setting(setting);
    {
        let mut m = MODE.lock().unwrap_or_else(|e| e.into_inner());
        if *m != mode {
            *m = mode.clone();
            GENERATION.fetch_add(1, Ordering::Relaxed);
        }
    }
    set_active_folder(match &mode {
        Mode::Folder(f) => f,
        _ => "",
    });
}

static RETIRED_PACK_IMAGES: Mutex<Vec<Arc<RenderImage>>> = Mutex::new(Vec::new());

/// Drains GPU images evicted when a custom folder icon pack was replaced or disabled.
pub fn take_retired_images() -> Vec<Arc<RenderImage>> {
    std::mem::take(&mut *RETIRED_PACK_IMAGES.lock().unwrap_or_else(|e| e.into_inner()))
}

fn retire_pack(old: Option<PackCache>) {
    let Some(old) = old else { return };
    let mut retired = RETIRED_PACK_IMAGES.lock().unwrap_or_else(|e| e.into_inner());
    retired.extend(old.images.into_values().flatten());
}

/// Activates a legacy folder pack by name (empty = none).
fn set_active_folder(pack_name: &str) {
    let mut g = ACTIVE_PACK.lock().unwrap_or_else(|e| e.into_inner());
    if pack_name.trim().is_empty() {
        retire_pack(g.take());
        return;
    }
    if g.as_ref().is_some_and(|c| c.name == pack_name) {
        return;
    }
    let Some(dir) = crate::util::config_dir().map(|d| d.join("themes").join(pack_name).join("icons")) else {
        retire_pack(g.take());
        return;
    };
    if !dir.is_dir() {
        retire_pack(g.take());
        return;
    }
    retire_pack(g.replace(PackCache {
        name: pack_name.to_string(),
        dir,
        generation: generation(),
        images: HashMap::new(),
        loading: std::collections::HashSet::new(),
    }));
}

fn pack_stem(is_dir: bool, ext: &str) -> String {
    if is_dir {
        "folder".to_string()
    } else if ext.is_empty() {
        "file".to_string()
    } else {
        ext.to_ascii_lowercase()
    }
}

/// Non-blocking cache lookup for custom folder icon packs (safe to call from `render()`).
pub fn lookup_nonblocking(is_dir: bool, ext: &str) -> PackLookup {
    let mut g = ACTIVE_PACK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cache) = g.as_mut() else {
        return PackLookup::Miss;
    };
    let key = pack_stem(is_dir, ext);
    if let Some(img) = cache.images.get(&key) {
        if let Some(img) = img {
            return PackLookup::Hit(img.clone());
        }
    } else {
        if cache.loading.insert(key) {
            return PackLookup::NeedsLoad;
        }
        return PackLookup::Miss;
    }
    if !is_dir && key != "file" {
        if let Some(img) = cache.images.get("file") {
            return match img {
                Some(img) => PackLookup::Hit(img.clone()),
                None => PackLookup::Miss,
            };
        }
        if cache.loading.insert("file".into()) {
            return PackLookup::NeedsLoad;
        }
    }
    PackLookup::Miss
}

/// Decodes the custom pack icon for `(is_dir, ext)` off the UI thread and stores it in `ACTIVE_PACK`.
pub fn load_custom_key(is_dir: bool, ext: &str) -> bool {
    let key = pack_stem(is_dir, ext);
    let (pack_name, pack_gen, dir) = {
        let g = ACTIVE_PACK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(c) = g.as_ref() else { return false };
        (c.name.clone(), c.generation, c.dir.clone())
    };
    let loaded = load_icon_from_dir(&dir, &key);
    let fallback = if loaded.is_none() && !is_dir && key != "file" {
        Some(load_icon_from_dir(&dir, "file"))
    } else {
        None
    };
    let mut g = ACTIVE_PACK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cache) = g.as_mut().filter(|c| c.name == pack_name && c.generation == pack_gen) else {
        return false;
    };
    cache.loading.remove(&key);
    cache.images.insert(key, loaded.clone());
    if let Some(fb) = fallback {
        cache.loading.remove("file");
        cache.images.entry("file".into()).or_insert(fb);
    }
    loaded.is_some() || cache.images.get("file").is_some_and(Option::is_some)
}

fn load_icon_from_dir(dir: &Path, stem: &str) -> Option<Arc<RenderImage>> {
    let svg_path = dir.join(format!("{stem}.svg"));
    if svg_path.is_file() {
        return render_svg(&svg_path, 32);
    }
    for ext in ["png", "ico", "webp"] {
        let p = dir.join(format!("{stem}.{ext}"));
        if p.is_file()
            && let Ok(img) = image::open(&p)
        {
            let mut rgba = img.resize_exact(32, 32, image::imageops::FilterType::Triangle).into_rgba8();
            for px in rgba.as_chunks_mut::<4>().0 {
                px.swap(0, 2); // RGBA -> BGRA for GPUI RenderImage
            }
            return Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])));
        }
    }
    None
}

fn render_svg(path: &Path, size: u32) -> Option<Arc<RenderImage>> {
    let data = std::fs::read(path).ok()?;
    let tree = crate::viewers::svg::parse(&data).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)?;
    let ts = tree.size();
    let sx = size as f32 / ts.width().max(1.0);
    let sy = size as f32 / ts.height().max(1.0);
    let scale = sx.min(sy);
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let mut bytes = pixmap.take();
    for px in bytes.as_chunks_mut::<4>().0 {
        px.swap(0, 2); // RGBA -> BGRA
    }
    let img = image::RgbaImage::from_raw(size, size, bytes)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_stems_fall_back_to_generic_file() {
        assert_eq!(legacy_stems(&SAMPLES[0]), ["folder"]);
        assert_eq!(legacy_stems(&SAMPLES[2]), ["folder"]);
        assert_eq!(legacy_stems(&SAMPLES[7]), ["pdf", "file"]);
        assert_eq!(legacy_stems(&Sample { is_dir: false, special: None, ext: "" }), ["file"]);
    }

    #[test]
    fn builtin_preview_has_one_slot_per_sample() {
        let v = preview_images("builtin", 32);
        assert_eq!(v.len(), SAMPLES.len());
        assert!(v.iter().all(Option::is_none));
    }

    #[test]
    fn fixed_theme_is_independent_of_active_mode() {
        let l = Loader::for_preview(Some("Nonexistent-theme".into()));
        assert_eq!(l.theme, "Nonexistent-theme");
        let names = l.sample_names(&SAMPLES[2]);
        assert_eq!(names[0], "folder-download");
    }
}
