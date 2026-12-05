//! Freedesktop Icon Theme Specification: `index.theme` parsing, directory
//! matching, icon lookup through the `Inherits` chain, MIME type -> icon
//! names, and rasterising the found file (SVG through resvg, PNG through
//! `image`) into premultiplied BGRA pixels.
//!
//! Everything here is plain data and file access with no UI types, so it runs
//! on a background thread and is unit-testable. It compiles on every
//! platform; only Linux ever activates it by default.

#![cfg_attr(windows, allow(dead_code))]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirKind {
    Fixed,
    Scalable,
    Threshold,
}

/// One `[<directory>]` section of `index.theme`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirInfo {
    pub path: String,
    pub size: u32,
    pub scale: u32,
    pub kind: DirKind,
    pub min: u32,
    pub max: u32,
    pub threshold: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThemeIndex {
    pub name: String,
    pub hidden: bool,
    pub inherits: Vec<String>,
    pub dirs: Vec<DirInfo>,
}

fn split_list(v: &str) -> impl Iterator<Item = String> + '_ {
    v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Parses an `index.theme` file. Localised keys (`Name[ru]`) are ignored.
pub fn parse_index_theme(text: &str) -> ThemeIndex {
    let mut sections: Vec<(String, HashMap<String, String>)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            sections.push((name.to_string(), HashMap::new()));
        } else if let Some((k, v)) = line.split_once('=')
            && let Some((_, map)) = sections.last_mut()
        {
            map.entry(k.trim().to_string()).or_insert_with(|| v.trim().to_string());
        }
    }
    let mut index = ThemeIndex::default();
    let Some((_, head)) = sections.iter().find(|(n, _)| n == "Icon Theme") else {
        return index;
    };
    index.name = head.get("Name").cloned().unwrap_or_default();
    index.hidden = head.get("Hidden").is_some_and(|v| v.eq_ignore_ascii_case("true"));
    index.inherits = head.get("Inherits").map(|v| split_list(v).collect()).unwrap_or_default();
    let mut listed: Vec<String> = head.get("Directories").map(|v| split_list(v).collect()).unwrap_or_default();
    if let Some(v) = head.get("ScaledDirectories") {
        listed.extend(split_list(v));
    }
    let mut seen = HashSet::new();
    for dir in listed {
        if !seen.insert(dir.clone()) {
            continue;
        }
        let Some((_, s)) = sections.iter().find(|(n, _)| *n == dir) else { continue };
        let num = |k: &str| s.get(k).and_then(|v| v.parse::<u32>().ok());
        let Some(size) = num("Size") else { continue };
        let kind = match s.get("Type").map(|t| t.to_ascii_lowercase()).as_deref() {
            Some("fixed") => DirKind::Fixed,
            Some("scalable") => DirKind::Scalable,
            _ => DirKind::Threshold,
        };
        index.dirs.push(DirInfo {
            path: dir,
            size,
            scale: num("Scale").unwrap_or(1).max(1),
            kind,
            min: num("MinSize").unwrap_or(size),
            max: num("MaxSize").unwrap_or(size),
            threshold: num("Threshold").unwrap_or(2),
        });
    }
    index
}

/// `DirectoryMatchesSize` of the specification (lookup itself ranks by `dir_distance`).
#[cfg_attr(not(test), allow(dead_code))]
pub fn dir_matches(d: &DirInfo, size: u32, scale: u32) -> bool {
    if d.scale != scale {
        return false;
    }
    match d.kind {
        DirKind::Fixed => d.size == size,
        DirKind::Scalable => d.min <= size && size <= d.max,
        DirKind::Threshold => {
            let (s, t) = (d.size as i64, d.threshold as i64);
            (s - t) <= size as i64 && size as i64 <= s + t
        }
    }
}

/// `DirectorySizeDistance` of the specification (0 = the directory fits).
pub fn dir_distance(d: &DirInfo, size: u32, scale: u32) -> u32 {
    let want = size as i64 * scale as i64;
    let sc = d.scale as i64;
    let (lo, hi) = match d.kind {
        DirKind::Fixed => (d.size as i64 * sc, d.size as i64 * sc),
        DirKind::Scalable => (d.min as i64 * sc, d.max as i64 * sc),
        DirKind::Threshold => ((d.size as i64 - d.threshold as i64) * sc, (d.size as i64 + d.threshold as i64) * sc),
    };
    if want < lo {
        (lo - want) as u32
    } else if want > hi {
        (want - hi) as u32
    } else {
        0
    }
}

// ---- icon names -------------------------------------------------------------

/// Icon names for a MIME type in lookup order: `<media>-<subtype>`, the
/// shared-mime-info generic icon, `<media>-x-generic`, then `unknown` and
/// `text-x-generic`.
pub fn mime_icon_names(mime: &str, generic: Option<&str>) -> Vec<String> {
    let mime = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut push = |n: String| {
        if !n.is_empty() && !out.contains(&n) {
            out.push(n);
        }
    };
    if let Some((media, _)) = mime.split_once('/') {
        push(mime.replace('/', "-"));
        if let Some(g) = generic {
            push(g.to_string());
        }
        push(format!("{media}-x-generic"));
    }
    push("unknown".into());
    push("text-x-generic".into());
    out
}

/// Icon names for a folder; `special` is e.g. `folder-download` or `user-home`.
pub fn folder_icon_names(special: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(s) = special {
        out.push(s.to_string());
    }
    out.push("folder".into());
    out
}

/// Special folder icon for an XDG user directory variable name.
fn user_dir_icon(var: &str) -> Option<&'static str> {
    Some(match var {
        "XDG_DESKTOP_DIR" => "user-desktop",
        "XDG_DOWNLOAD_DIR" => "folder-download",
        "XDG_DOCUMENTS_DIR" => "folder-documents",
        "XDG_MUSIC_DIR" => "folder-music",
        "XDG_PICTURES_DIR" => "folder-pictures",
        "XDG_VIDEOS_DIR" => "folder-videos",
        "XDG_TEMPLATES_DIR" => "folder-templates",
        "XDG_PUBLICSHARE_DIR" => "folder-publicshare",
        _ => return None,
    })
}

/// Maps folder paths to special icon names (home, XDG user dirs, trash).
#[derive(Clone, Debug, Default)]
pub struct SpecialDirs {
    list: Vec<(PathBuf, &'static str)>,
}

impl SpecialDirs {
    /// Builds the map from the text of `user-dirs.dirs` (may be empty) and `$HOME`.
    pub fn from_user_dirs(text: &str, home: &Path) -> SpecialDirs {
        let mut list = vec![(home.to_path_buf(), "user-home")];
        let mut seen: HashSet<&str> = HashSet::new();
        for line in text.lines() {
            let line = line.trim();
            let Some((var, val)) = line.split_once('=') else { continue };
            let Some(icon) = user_dir_icon(var.trim()) else { continue };
            let val = val.trim().trim_matches('"');
            let path = match val.strip_prefix("$HOME") {
                Some(rest) => home.join(rest.trim_start_matches('/')),
                None => PathBuf::from(val),
            };
            if path != home && path.is_absolute() {
                seen.insert(icon);
                list.push((path, icon));
            }
        }
        for (var, name) in [
            ("XDG_DESKTOP_DIR", "Desktop"),
            ("XDG_DOWNLOAD_DIR", "Downloads"),
            ("XDG_DOCUMENTS_DIR", "Documents"),
            ("XDG_MUSIC_DIR", "Music"),
            ("XDG_PICTURES_DIR", "Pictures"),
            ("XDG_VIDEOS_DIR", "Videos"),
        ] {
            if let Some(icon) = user_dir_icon(var)
                && !seen.contains(icon)
            {
                list.push((home.join(name), icon));
            }
        }
        list.push((home.join(".local/share/Trash"), "user-trash"));
        SpecialDirs { list }
    }

    pub fn load() -> SpecialDirs {
        let Some(home) = dirs::home_dir() else { return SpecialDirs::default() };
        let cfg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let text = std::fs::read_to_string(cfg.join("user-dirs.dirs")).unwrap_or_default();
        SpecialDirs::from_user_dirs(&text, &home)
    }

    pub fn name_of(&self, path: &Path) -> Option<&'static str> {
        if path == Path::new("/") {
            return Some("drive-harddisk");
        }
        self.list.iter().find(|(p, _)| p == path).map(|(_, n)| *n)
    }
}

// ---- MIME database ----------------------------------------------------------

/// Data from shared-mime-info: generic icons and extension globs.
#[derive(Clone, Debug, Default)]
pub struct MimeDb {
    generic: HashMap<String, String>,
    exts: HashMap<String, String>,
}

impl MimeDb {
    /// Reads `mime/generic-icons` and `mime/globs2` from the given data dirs
    /// (highest priority first).
    pub fn load(data_dirs: &[PathBuf]) -> MimeDb {
        let mut db = MimeDb::default();
        let mut weights: HashMap<String, u32> = HashMap::new();
        for d in data_dirs.iter().rev() {
            if let Ok(t) = std::fs::read_to_string(d.join("mime/generic-icons")) {
                db.add_generic(&t);
            }
        }
        for d in data_dirs.iter().rev() {
            if let Ok(t) = std::fs::read_to_string(d.join("mime/globs2")) {
                db.add_globs(&t, &mut weights);
            }
        }
        db
    }

    pub fn add_generic(&mut self, text: &str) {
        for line in text.lines() {
            if let Some((m, i)) = line.split_once(':')
                && !m.starts_with('#')
            {
                self.generic.insert(m.trim().to_string(), i.trim().to_string());
            }
        }
    }

    /// `weight:mime:glob[:flags]` lines; only plain `*.ext` globs are used.
    pub fn add_globs(&mut self, text: &str, weights: &mut HashMap<String, u32>) {
        for line in text.lines() {
            if line.starts_with('#') {
                continue;
            }
            let mut p = line.splitn(4, ':');
            let (Some(w), Some(mime), Some(glob)) = (p.next(), p.next(), p.next()) else { continue };
            let Some(ext) = glob.strip_prefix("*.") else { continue };
            if ext.is_empty() || ext.contains(['*', '?', '[', '.']) {
                continue;
            }
            let w = w.parse::<u32>().unwrap_or(50);
            let ext = ext.to_ascii_lowercase();
            if weights.get(&ext).is_none_or(|old| w >= *old) {
                weights.insert(ext.clone(), w);
                self.exts.insert(ext, mime.to_string());
            }
        }
    }

    pub fn generic_icon(&self, mime: &str) -> Option<&str> {
        self.generic.get(mime).map(String::as_str)
    }

    pub fn mime_for_ext(&self, ext: &str) -> Option<&str> {
        self.exts.get(&ext.to_ascii_lowercase()).map(String::as_str)
    }
}

// ---- search roots -------------------------------------------------------------

/// `$XDG_DATA_HOME` (default `~/.local/share`).
pub fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")))
}

/// `$XDG_DATA_HOME` followed by `$XDG_DATA_DIRS` (default `/usr/local/share:/usr/share`).
pub fn data_dirs() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    out.extend(data_home());
    let dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|s| !s.is_empty());
    let dirs = dirs.unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    out.extend(dirs.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    out
}

/// Directories that hold themes, in priority order.
pub fn icon_roots() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Some(d) = data_home() {
        out.push(d.join("icons"));
    }
    if let Some(h) = dirs::home_dir() {
        out.push(h.join(".icons"));
    }
    for d in data_dirs().into_iter().skip(1) {
        out.push(d.join("icons"));
    }
    out.dedup();
    out
}

pub fn pixmap_dirs() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = data_dirs().into_iter().skip(1).map(|d| d.join("pixmaps")).collect();
    out.push(PathBuf::from("/usr/share/pixmaps"));
    out.dedup();
    out
}

/// An installed theme, for the settings list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeInfo {
    /// Directory name; what `Inherits` and desktop settings refer to.
    pub id: String,
    /// `Name=` of `index.theme`.
    pub name: String,
}

/// Visible themes (with directories) found under `roots`.
pub fn list_themes(roots: &[PathBuf]) -> Vec<ThemeInfo> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for root in roots {
        let Ok(rd) = std::fs::read_dir(root) else { continue };
        let mut names: Vec<_> = rd.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
        names.sort();
        for id in names {
            if seen.contains(&id) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(root.join(&id).join("index.theme")) else { continue };
            let idx = parse_index_theme(&text);
            if idx.hidden || idx.dirs.is_empty() {
                continue;
            }
            seen.insert(id.clone());
            let name = if idx.name.is_empty() { id.clone() } else { idx.name };
            out.push(ThemeInfo { id, name });
        }
    }
    out.sort_by_key(|t| t.name.to_lowercase());
    out
}

/// The desktop's current icon theme id (KDE and GTK settings, gsettings).
pub fn detect_system_theme() -> Option<String> {
    let cfg_home = || {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
    };
    let kde = || ini_value(&std::fs::read_to_string(cfg_home()?.join("kdeglobals")).ok()?, Some("Icons"), "Theme");
    let gtk = || {
        ini_value(
            &std::fs::read_to_string(cfg_home()?.join("gtk-3.0/settings.ini")).ok()?,
            Some("Settings"),
            "gtk-icon-theme-name",
        )
    };
    let gsettings = || {
        let out = std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "icon-theme"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        let t = String::from_utf8_lossy(&out.stdout);
        let t = t.trim().trim_matches('\'').trim_matches('"').to_string();
        (out.status.success() && !t.is_empty()).then_some(t)
    };
    let is_kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_ascii_uppercase().contains("KDE"));
    if is_kde {
        kde().or_else(gsettings).or_else(gtk)
    } else {
        gsettings().or_else(gtk).or_else(kde)
    }
}

/// `key=value` of a section in an ini text.
pub fn ini_value(text: &str, section: Option<&str>, key: &str) -> Option<String> {
    let mut current: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = Some(s.to_string());
        } else if let Some((k, v)) = line.split_once('=')
            && k.trim() == key
            && section.is_none_or(|s| current.as_deref() == Some(s))
        {
            let v = v.trim();
            return (!v.is_empty()).then(|| v.to_string());
        }
    }
    None
}

// ---- lookup -----------------------------------------------------------------

const EXT_SVG: u8 = 1;
const EXT_PNG: u8 = 2;

struct Theme {
    /// (theme directory, parsed index) per search root that has this theme.
    parts: Vec<(PathBuf, ThemeIndex)>,
}

/// Looks icons up in installed themes. Directory listings, parsed indexes
/// and results are cached, so each directory is read from disk once.
pub struct Resolver {
    roots: Vec<PathBuf>,
    pixmaps: Vec<PathBuf>,
    themes: HashMap<String, Option<Arc<Theme>>>,
    listings: HashMap<PathBuf, Arc<HashMap<String, u8>>>,
    cache: HashMap<(String, String, u32, u32), Option<PathBuf>>,
}

impl Resolver {
    pub fn new(roots: Vec<PathBuf>, pixmaps: Vec<PathBuf>) -> Resolver {
        Resolver { roots, pixmaps, themes: HashMap::new(), listings: HashMap::new(), cache: HashMap::new() }
    }

    pub fn system() -> Resolver {
        Resolver::new(icon_roots(), pixmap_dirs())
    }

    fn theme(&mut self, id: &str) -> Option<Arc<Theme>> {
        if let Some(t) = self.themes.get(id) {
            return t.clone();
        }
        let mut parts = Vec::new();
        for root in &self.roots {
            let dir = root.join(id);
            if let Ok(text) = std::fs::read_to_string(dir.join("index.theme")) {
                parts.push((dir, parse_index_theme(&text)));
            }
        }
        let t = (!parts.is_empty()).then(|| Arc::new(Theme { parts }));
        self.themes.insert(id.to_string(), t.clone());
        t
    }

    /// The theme followed by everything it inherits, ending with `hicolor`.
    pub fn chain(&mut self, id: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut stack = vec![id.to_string()];
        // Depth-first in declaration order.
        while let Some(cur) = stack.pop() {
            if out.contains(&cur) || out.len() > 32 {
                continue;
            }
            out.push(cur.clone());
            if let Some(t) = self.theme(&cur) {
                let mut inh: Vec<String> = Vec::new();
                for (_, idx) in &t.parts {
                    for i in &idx.inherits {
                        if !inh.contains(i) {
                            inh.push(i.clone());
                        }
                    }
                }
                stack.extend(inh.into_iter().rev());
            }
        }
        if !out.iter().any(|t| t == "hicolor") {
            out.push("hicolor".into());
        }
        out
    }

    fn listing(&mut self, dir: &Path) -> Arc<HashMap<String, u8>> {
        if let Some(l) = self.listings.get(dir) {
            return l.clone();
        }
        let mut map: HashMap<String, u8> = HashMap::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let name = e.file_name();
                let Some(name) = name.to_str() else { continue };
                let Some((stem, ext)) = name.rsplit_once('.') else { continue };
                let bit = match ext {
                    "svg" => EXT_SVG,
                    "png" => EXT_PNG,
                    _ => continue,
                };
                *map.entry(stem.to_string()).or_default() |= bit;
            }
        }
        let l = Arc::new(map);
        self.listings.insert(dir.to_path_buf(), l.clone());
        l
    }

    /// Best file for `name` inside one theme (not its parents): a scalable SVG
    /// that covers the size, else the directory closest in size.
    fn find_in_theme(&mut self, theme: &Arc<Theme>, name: &str, size: u32, scale: u32) -> Option<PathBuf> {
        // (distance, not scalable, not svg) -> lower is better
        let mut best: Option<((u32, u8, u8), PathBuf)> = None;
        for (tdir, idx) in &theme.parts {
            for d in &idx.dirs {
                let dir = tdir.join(&d.path);
                let bits = self.listing(&dir).get(name).copied().unwrap_or(0);
                if bits == 0 {
                    continue;
                }
                let (ext, ext_rank) = if bits & EXT_SVG != 0 { ("svg", 0) } else { ("png", 1) };
                let score = (dir_distance(d, size, scale), (d.kind != DirKind::Scalable) as u8, ext_rank);
                if best.as_ref().is_none_or(|(b, _)| score < *b) {
                    best = Some((score, dir.join(format!("{name}.{ext}"))));
                }
            }
        }
        best.map(|(_, p)| p)
    }

    /// Finds the first of `names` in `theme_id`, its parents and `hicolor`
    /// (theme first, then name), else loose files in the pixmaps dirs.
    pub fn find(&mut self, theme_id: &str, names: &[String], size: u32, scale: u32) -> Option<PathBuf> {
        for t in self.chain(theme_id) {
            let Some(theme) = self.theme(&t) else { continue };
            for name in names {
                let key = (t.clone(), name.clone(), size, scale);
                let hit = match self.cache.get(&key) {
                    Some(h) => h.clone(),
                    None => {
                        let h = self.find_in_theme(&theme, name, size, scale);
                        self.cache.insert(key, h.clone());
                        h
                    }
                };
                if hit.is_some() {
                    return hit;
                }
            }
        }
        for name in names {
            for dir in self.pixmaps.clone() {
                let bits = self.listing(&dir).get(name.as_str()).copied().unwrap_or(0);
                if bits != 0 {
                    return Some(dir.join(format!("{name}.{}", if bits & EXT_SVG != 0 { "svg" } else { "png" })));
                }
            }
        }
        None
    }
}

// ---- rasterising ------------------------------------------------------------

/// Renders an SVG or PNG icon into a `px` x `px` image of premultiplied BGRA
/// pixels (the layout GPUI expects), keeping the aspect ratio.
pub fn render_icon(path: &Path, px: u32) -> Option<(u32, u32, Vec<u8>)> {
    let mut rgba = if path.extension().is_some_and(|e| e == "svg") {
        render_svg(path, px)?
    } else {
        render_png(path, px)?
    };
    for p in rgba.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Some((px, px, rgba))
}

/// Premultiplied RGBA.
fn render_svg(path: &Path, px: u32) -> Option<Vec<u8>> {
    let data = std::fs::read(path).ok()?;
    let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default()).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(px, px)?;
    let size = tree.size();
    let (w, h) = (size.width().max(1.0), size.height().max(1.0));
    let scale = (px as f32 / w).min(px as f32 / h);
    let (tx, ty) = ((px as f32 - w * scale) / 2.0, (px as f32 - h * scale) / 2.0);
    resvg::render(&tree, resvg::tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, tx, ty), &mut pixmap.as_mut());
    Some(pixmap.take())
}

/// Premultiplied RGBA.
fn render_png(path: &Path, px: u32) -> Option<Vec<u8>> {
    let src = image::open(path).ok()?.into_rgba8();
    let (w, h) = src.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let scale = (px as f32 / w as f32).min(px as f32 / h as f32);
    let (nw, nh) = (((w as f32 * scale).round() as u32).clamp(1, px), ((h as f32 * scale).round() as u32).clamp(1, px));
    let fitted = if (nw, nh) == (w, h) {
        src
    } else {
        image::imageops::resize(&src, nw, nh, image::imageops::FilterType::Lanczos3)
    };
    let mut canvas = image::RgbaImage::new(px, px);
    image::imageops::overlay(&mut canvas, &fitted, ((px - nw) / 2) as i64, ((px - nh) / 2) as i64);
    let mut bytes = canvas.into_raw();
    for p in bytes.as_chunks_mut::<4>().0 {
        let a = p[3] as u32;
        for c in &mut p[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = "\
[Icon Theme]
Name=Fake
Name[ru]=Фейк
Inherits=Parent, Other
Directories=16x16/mimetypes,scalable/mimetypes,32x32@2/mimetypes,48x48/apps
ScaledDirectories=32x32@2/mimetypes
Hidden=false

[16x16/mimetypes]
Size=16
Type=Fixed

[scalable/mimetypes]
Size=64
MinSize=8
MaxSize=512
Type=Scalable

[32x32@2/mimetypes]
Size=32
Scale=2
Type=Threshold
Threshold=4

[48x48/apps]
Size=48
";

    #[test]
    fn parses_index() {
        let i = parse_index_theme(INDEX);
        assert_eq!(i.name, "Fake");
        assert!(!i.hidden);
        assert_eq!(i.inherits, vec!["Parent", "Other"]);
        assert_eq!(i.dirs.len(), 4); // duplicate ScaledDirectories entry dropped
        assert_eq!(i.dirs[0].kind, DirKind::Fixed);
        assert_eq!((i.dirs[1].min, i.dirs[1].max, i.dirs[1].kind), (8, 512, DirKind::Scalable));
        assert_eq!((i.dirs[2].scale, i.dirs[2].threshold), (2, 4));
        // defaults: Type=Threshold, Threshold=2, Scale=1, Min/Max = Size
        assert_eq!((i.dirs[3].kind, i.dirs[3].threshold, i.dirs[3].scale, i.dirs[3].min), (DirKind::Threshold, 2, 1, 48));
    }

    #[test]
    fn matches_by_size_scale_and_type() {
        let i = parse_index_theme(INDEX);
        let (fixed, scal, thr2, thr1) = (&i.dirs[0], &i.dirs[1], &i.dirs[2], &i.dirs[3]);
        assert!(dir_matches(fixed, 16, 1) && !dir_matches(fixed, 17, 1) && !dir_matches(fixed, 16, 2));
        assert!(dir_matches(scal, 8, 1) && dir_matches(scal, 512, 1) && !dir_matches(scal, 513, 1));
        assert!(dir_matches(thr2, 28, 2) && dir_matches(thr2, 36, 2) && !dir_matches(thr2, 37, 2));
        assert!(!dir_matches(thr2, 32, 1));
        assert!(dir_matches(thr1, 50, 1) && !dir_matches(thr1, 51, 1));
        assert_eq!(dir_distance(fixed, 16, 1), 0);
        assert_eq!(dir_distance(fixed, 24, 1), 8);
        assert_eq!(dir_distance(fixed, 16, 2), 16); // 32 wanted, 16 offered
        assert_eq!(dir_distance(scal, 600, 1), 88);
        assert_eq!(dir_distance(thr2, 16, 2), 24); // 32 wanted, 56 at least
        assert_eq!(dir_distance(thr2, 30, 2), 0); // 60 is inside 56..=72
    }

    #[test]
    fn mime_names() {
        assert_eq!(
            mime_icon_names("application/pdf", Some("x-office-document")),
            ["application-pdf", "x-office-document", "application-x-generic", "unknown", "text-x-generic"]
        );
        assert_eq!(mime_icon_names("text/x-python", None), ["text-x-python", "text-x-generic", "unknown"]);
        assert_eq!(mime_icon_names("image/svg+xml", None)[0], "image-svg+xml");
        assert_eq!(mime_icon_names("image/png", None)[1], "image-x-generic");
        assert_eq!(mime_icon_names("", None), ["unknown", "text-x-generic"]);
        assert_eq!(folder_icon_names(Some("folder-download")), ["folder-download", "folder"]);
    }

    // XDG user dirs are Unix paths.
    #[cfg(unix)]
    #[test]
    fn mime_db_and_special_dirs() {
        let mut db = MimeDb::default();
        db.add_generic("application/pdf:x-office-document\n");
        let mut w = HashMap::new();
        db.add_globs("50:text/x-python:*.py\n80:text/x-other:*.py\n50:application/x-tar:*.tar.gz\n50:x/y:Makefile\n", &mut w);
        assert_eq!(db.generic_icon("application/pdf"), Some("x-office-document"));
        assert_eq!(db.mime_for_ext("PY"), Some("text/x-other"));
        assert_eq!(db.mime_for_ext("gz"), None);
        let home = Path::new("/home/u");
        let s = SpecialDirs::from_user_dirs("XDG_DOWNLOAD_DIR=\"$HOME/Загрузки\"\n", home);
        assert_eq!(s.name_of(home), Some("user-home"));
        assert_eq!(s.name_of(&home.join("Загрузки")), Some("folder-download"));
        assert_eq!(s.name_of(&home.join("Documents")), Some("folder-documents"));
        assert_eq!(s.name_of(&home.join("src")), None);
    }

    #[test]
    fn ini_values() {
        let t = "[General]\nTheme=no\n[Icons]\nTheme=breeze\n";
        assert_eq!(ini_value(t, Some("Icons"), "Theme").as_deref(), Some("breeze"));
        assert_eq!(ini_value(t, None, "Theme").as_deref(), Some("no"));
    }

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn resolves_through_inherits_and_hicolor() {
        let root = std::env::temp_dir().join(format!("folderfox-icon-fd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let icons = root.join("icons");
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'/>";
        write(
            &icons.join("Child/index.theme"),
            "[Icon Theme]\nName=Child\nInherits=Parent\nDirectories=scalable/mimetypes,16x16/mimetypes\n\
             [scalable/mimetypes]\nSize=64\nMinSize=8\nMaxSize=256\nType=Scalable\n\
             [16x16/mimetypes]\nSize=16\nType=Fixed\n",
        );
        write(&icons.join("Child/scalable/mimetypes/text-x-python.svg"), svg);
        write(&icons.join("Child/16x16/mimetypes/text-x-python.png"), "x");
        write(&icons.join("Child/16x16/mimetypes/image-x-generic.png"), "x");
        write(
            &icons.join("Parent/index.theme"),
            "[Icon Theme]\nName=Parent\nDirectories=48x48/places\n[48x48/places]\nSize=48\nType=Fixed\n",
        );
        write(&icons.join("Parent/48x48/places/folder.png"), "x");
        write(
            &icons.join("hicolor/index.theme"),
            "[Icon Theme]\nName=hicolor\nDirectories=48x48/mimetypes\n[48x48/mimetypes]\nSize=48\nType=Fixed\n",
        );
        write(&icons.join("hicolor/48x48/mimetypes/application-pdf.png"), "x");
        let pix = root.join("pixmaps");
        write(&pix.join("loose.png"), "x");

        let mut r = Resolver::new(vec![icons.clone()], vec![pix]);
        assert_eq!(r.chain("Child"), ["Child", "Parent", "hicolor"]);
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // SVG preferred over the exact-size PNG.
        let p = r.find("Child", &names(&["text-x-python"]), 16, 1).unwrap();
        assert!(p.ends_with("Child/scalable/mimetypes/text-x-python.svg"), "{p:?}");
        // Only a PNG exists: use it.
        let p = r.find("Child", &names(&["image-x-generic"]), 32, 1).unwrap();
        assert!(p.ends_with("Child/16x16/mimetypes/image-x-generic.png"));
        // Found in the parent.
        let p = r.find("Child", &names(&["folder"]), 16, 1).unwrap();
        assert!(p.ends_with("Parent/48x48/places/folder.png"));
        // hicolor fallback although not inherited explicitly; names are tried in order.
        let p = r.find("Child", &names(&["nope", "application-pdf"]), 16, 1).unwrap();
        assert!(p.ends_with("hicolor/48x48/mimetypes/application-pdf.png"));
        // Loose pixmap, and a miss.
        assert!(r.find("Child", &names(&["loose"]), 16, 1).unwrap().ends_with("pixmaps/loose.png"));
        assert!(r.find("Child", &names(&["missing"]), 16, 1).is_none());
        // Unknown theme still reaches hicolor.
        assert!(r.find("Nonexistent", &names(&["application-pdf"]), 16, 1).is_some());
        // Theme listing.
        let l = list_themes(std::slice::from_ref(&icons));
        assert_eq!(l.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["Child", "hicolor", "Parent"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn renders_svg() {
        let root = std::env::temp_dir().join(format!("folderfox-icon-fd-svg-{}", std::process::id()));
        let svg = root.join("a.svg");
        write(
            &svg,
            "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'><rect width='10' height='10' fill='#ff0000'/></svg>",
        );
        let (w, h, px) = render_icon(&svg, 8).unwrap();
        assert_eq!((w, h, px.len()), (8, 8, 8 * 8 * 4));
        // BGRA red, opaque
        assert_eq!(&px[..4], &[0, 0, 255, 255]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
