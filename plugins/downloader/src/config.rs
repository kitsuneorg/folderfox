//! The options of the plugin and the folder a download goes to.

use std::path::{Path, PathBuf};

use folderfox_plugin::Values;

use crate::common::*;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    pub base: PathBuf,
    /// Folders by type inside `base`.
    pub sort: bool,
    /// Site → folder.
    pub rules: Vec<(String, PathBuf)>,
    pub parallel: usize,
    pub connections: usize,
    pub quality: String,
    /// Bytes per second, 0 = any.
    pub rate: u64,
    pub seed: bool,
    pub proxy: String,
    pub cookies: bool,
}

impl Config {
    pub fn new(v: &Values, downloads: &Path) -> Self {
        let text = |id: &str| v.get(id).map_or("", |s| s.trim());
        let number = |id: &str, max: usize, or: usize| text(id).parse().map_or(or, |n: usize| n.clamp(1, max));
        let folder = PathBuf::from(text("folder"));
        let base = if folder.is_absolute() { folder } else { downloads.to_path_buf() };
        let rules = text("rules").lines().filter_map(|l| {
            let (site, dir) = l.split_once('=')?;
            let site = site.trim().to_lowercase();
            let site = if site.contains("://") { host(&site) } else { site.trim_start_matches("www.").to_string() };
            // `join` keeps an absolute folder as it is.
            (!site.is_empty() && !dir.trim().is_empty()).then(|| (site, base.join(dir.trim())))
        });
        let megabytes: f64 = text("limit").replace(',', ".").parse().unwrap_or(0.);
        Self {
            sort: text("sort") == "1",
            rules: rules.collect(),
            parallel: number("parallel", 10, 3),
            connections: number("connections", 16, 8),
            quality: text("quality").to_string(),
            rate: (megabytes.clamp(0., 100_000.) * 1024. * 1024.) as u64,
            seed: text("seed") == "1",
            proxy: text("proxy").to_string(),
            cookies: text("cookies") == "1",
            base,
        }
    }

    /// Folder for something from `url`; `group` is its folder when sorting.
    pub fn folder(&self, url: &str, group: Option<&str>) -> PathBuf {
        let host = host(url);
        if let Some((_, dir)) = self.rules.iter().find(|(site, _)| on_site(&host, site)) {
            return dir.clone();
        }
        match group.filter(|_| self.sort) {
            Some(g) => self.base.join(g),
            None => self.base.clone(),
        }
    }
}

/// Folder name for a kind of file.
pub fn group(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_lowercase();
    Some(match ext.as_str() {
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "m4v" | "ts" | "flv" => t("Video", "Видео"),
        "mp3" | "flac" | "ogg" | "opus" | "m4a" | "wav" | "aac" | "wma" | "ape" => t("Music", "Музыка"),
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "avif" | "heic" | "tif" | "tiff" | "psd" => {
            t("Pictures", "Картинки")
        }
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "xls" | "xlsx" | "ods" | "ppt" | "pptx" | "epub"
        | "fb2" | "djvu" | "csv" => t("Documents", "Документы"),
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "bz2" | "zst" | "tgz" | "iso" | "img" => t("Archives", "Архивы"),
        "exe" | "msi" | "msix" | "apk" | "deb" | "rpm" | "appimage" | "dmg" | "jar" => t("Programs", "Программы"),
        "torrent" => t("Torrents", "Торренты"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_read_with_care() {
        let home = std::env::temp_dir();
        let values: Values = [
            ("rules", "example.com = art\nhttps://www.B.example/x= /b\nbroken\n = x"),
            ("limit", "1,5"),
            ("parallel", "99"),
            ("connections", "many"),
            ("sort", "1"),
            ("folder", "not/absolute"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into();
        let c = Config::new(&values, &home);
        assert_eq!((c.rate, c.parallel, c.connections), (1_572_864, 10, 8));
        assert_eq!(c.rules.len(), 2);
        assert_eq!(c.folder("https://i.example.com/1.png", Some("Pictures")), home.join("art"));
        assert_eq!(c.folder("https://b.example/1.png", None), home.join("/b"));
        assert_eq!(c.folder("https://c.example/1.png", Some("Pictures")), home.join("Pictures"));
        assert_eq!(c.folder("https://c.example/1", None), home);
    }
}
