//! Cross-platform helpers backing Linux parity (and unit-tested on every OS):
//! - FreeDesktop `.trashinfo` parser & percent-decoding (`~/.local/share/Trash`)
//! - Portable metadata reader (image dimensions, audio tags/duration/bitrate via `lofty`,
//!   PDF page count via `hayro`) for Details Property Columns on Linux
//! - Fast 2-second TCP reachability probe (`tcp_probe`) for SMB/SSH/FTP hosts
//! - Local cloud sync folder auto-discovery (Nextcloud, Dropbox, Yandex.Disk, etc.)

#![cfg_attr(windows, allow(dead_code))]

use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use folderfox_core::propcols::PropValue;

/// Curated property columns available everywhere (matches Windows canonical keys).
#[cfg_attr(windows, allow(dead_code))]
pub const PORTABLE_PROPS: &[(&str, &str)] = &[
    ("System.Image.Dimensions", "Размеры (изображение)"),
    ("System.Media.Duration", "Продолжительность"),
    ("System.Music.Artist", "Исполнитель"),
    ("System.Music.AlbumTitle", "Альбом"),
    ("System.Title", "Название"),
    ("System.Audio.EncodingBitrate", "Битрейт аудио"),
    ("System.Document.PageCount", "Страниц"),
];

/// Parsed contents of a FreeDesktop `*.trashinfo` metadata file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashInfo {
    pub original_path: PathBuf,
    pub deletion_date: String,
}

/// Parses a FreeDesktop `.trashinfo` file body (`[Trash Info]\nPath=...\nDeletionDate=...`).
pub fn parse_trashinfo(text: &str, trash_root: &Path) -> Option<TrashInfo> {
    let mut in_section = false;
    let mut raw_path: Option<&str> = None;
    let mut deletion_date = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            in_section = t == "[Trash Info]";
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some(p) = t.strip_prefix("Path=") {
            raw_path = Some(p);
        } else if let Some(d) = t.strip_prefix("DeletionDate=") {
            deletion_date = d.to_string();
        }
    }
    let decoded = percent_decode(raw_path?);
    if decoded.is_empty() || decoded.contains('\0') {
        return None;
    }
    let path = PathBuf::from(&decoded);
    if path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return None;
    }
    let original_path = if path.is_absolute() {
        path
    } else {
        trash_root.parent().unwrap_or(trash_root).join(path)
    };
    Some(TrashInfo { original_path, deletion_date })
}

/// Decodes `%XX` sequences in a FreeDesktop Trash `Path=` entry.
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Fast non-hanging TCP reachability check for remote URI hosts (`smb://`, `sftp://`, `ftp://`).
pub fn probe_uri_reachable(uri: &str, timeout: Duration) -> bool {
    let Some((scheme, rest)) = uri.split_once("://") else {
        return true;
    };
    let default_port = match scheme.to_ascii_lowercase().as_str() {
        "smb" => 445u16,
        "sftp" | "ssh" => 22,
        "ftp" => 21,
        "ftps" => 990,
        _ => return true,
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.is_empty() {
        return true;
    }
    let addr_str = if host_port.contains(':') && !host_port.ends_with(']') {
        host_port.to_string()
    } else {
        format!("{host_port}:{default_port}")
    };
    let Ok(addrs) = addr_str.to_socket_addrs() else {
        return false;
    };
    for addr in addrs {
        if TcpStream::connect_timeout(&addr, timeout).is_ok() {
            return true;
        }
    }
    false
}

/// Discovers common local cloud sync directories under `home` (used on Linux sidebar).
pub fn discover_local_cloud_dirs(home: &Path) -> Vec<(String, PathBuf)> {
    const CANDIDATES: &[(&str, &str)] = &[
        ("Nextcloud", "Nextcloud"),
        ("ownCloud", "ownCloud"),
        ("Dropbox", "Dropbox"),
        ("Yandex.Disk", "Yandex.Disk"),
        ("Google Drive", "Google Drive"),
        ("Google Drive", "GoogleDrive"),
        ("Insync", "Insync"),
        ("OneDrive", "OneDrive"),
        ("MEGA", "MEGA"),
        ("pCloud", "pCloudDrive"),
        ("Cloudreve", "Cloudreve"),
        ("Immich", "Immich"),
    ];
    let mut out = Vec::new();
    for &(label, folder) in CANDIDATES {
        let p = home.join(folder);
        if p.is_dir() && !out.iter().any(|(_, existing)| existing == &p) {
            out.push((label.to_string(), p));
        }
    }
    out
}

/// Reads portable file properties (image dimensions, audio tags/duration/bitrate, PDF pages)
/// without Windows `IPropertyStore`. Safe to call on background threads on any OS.
#[cfg_attr(windows, allow(dead_code))]
pub fn read_portable_properties(path: &Path, canonicals: &[String]) -> Vec<PropValue> {
    if canonicals.is_empty() || path.is_dir() {
        return vec![PropValue::Empty; canonicals.len()];
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let is_image = matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "ico" | "qoi" | "tga" | "jxl" | "avif" | "heic" | "heif"
    );
    let is_audio = matches!(
        ext.as_str(),
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" | "aiff" | "wma"
    );
    let is_pdf = ext == "pdf";

    let img_dims = if is_image && canonicals.iter().any(|c| c == "System.Image.Dimensions") {
        read_image_dimensions(path)
    } else {
        None
    };

    let audio_info = if is_audio
        && canonicals.iter().any(|c| {
            matches!(
                c.as_str(),
                "System.Media.Duration"
                    | "System.Music.Artist"
                    | "System.Music.AlbumTitle"
                    | "System.Title"
                    | "System.Audio.EncodingBitrate"
            )
        }) {
        read_audio_props(path)
    } else {
        None
    };

    let pdf_pages = if is_pdf && canonicals.iter().any(|c| c == "System.Document.PageCount") {
        crate::viewers::pdf::info_light(path).ok().map(|pages| pages as u64)
    } else {
        None
    };

    canonicals
        .iter()
        .map(|c| match c.as_str() {
            "System.Image.Dimensions" => match img_dims {
                Some((w, h)) => PropValue::Text(format!("{w} × {h}")),
                None => PropValue::Empty,
            },
            "System.Media.Duration" => match audio_info.as_ref().filter(|a| a.duration_ms > 0) {
                Some(a) => {
                    let secs = a.duration_ms / 1000;
                    let mins = secs / 60;
                    let rem = secs % 60;
                    PropValue::Unsigned {
                        raw: a.duration_ms,
                        display: format!("{mins}:{rem:02}"),
                    }
                }
                None => PropValue::Empty,
            },
            "System.Music.Artist" => audio_info
                .as_ref()
                .and_then(|a| a.artist.clone())
                .map(PropValue::Text)
                .unwrap_or(PropValue::Empty),
            "System.Music.AlbumTitle" => audio_info
                .as_ref()
                .and_then(|a| a.album.clone())
                .map(PropValue::Text)
                .unwrap_or(PropValue::Empty),
            "System.Title" => audio_info
                .as_ref()
                .and_then(|a| a.title.clone())
                .map(PropValue::Text)
                .unwrap_or(PropValue::Empty),
            "System.Audio.EncodingBitrate" => match audio_info.as_ref().and_then(|a| a.bitrate_kbps) {
                Some(kbps) => PropValue::Unsigned {
                    raw: kbps as u64,
                    display: crate::i18n::trf("{} кбит/с", &[&kbps]),
                },
                None => PropValue::Empty,
            },
            "System.Document.PageCount" => match pdf_pages {
                Some(n) => PropValue::Unsigned {
                    raw: n,
                    display: n.to_string(),
                },
                None => PropValue::Empty,
            },
            _ => PropValue::Empty,
        })
        .collect()
}

struct AudioMeta {
    duration_ms: u64,
    bitrate_kbps: Option<u32>,
    artist: Option<String>,
    album: Option<String>,
    title: Option<String>,
}

fn read_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    if crate::preview::is_modern_photo_ext(path) || crate::photo_codecs::is_modern_photo_file(path) {
        match crate::preview_client::decode_photo_thumb(path, 64) {
            Ok((_, _, _, info)) => {
                return info.iter().find_map(|(_, value)| {
                    let (w, h) = value.split_once('×')?;
                    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
                });
            }
            Err(crate::preview_client::WorkerError::Unavailable) => {}
            Err(_) => return None,
        }
    }
    image::image_dimensions(path).ok()
}

fn read_audio_props(path: &Path) -> Option<AudioMeta> {
    match crate::preview_client::inspect_audio(path, 0) {
        Ok((meta, _cover)) => Some(AudioMeta {
            duration_ms: meta.duration_secs.unwrap_or(0).saturating_mul(1000),
            bitrate_kbps: meta.bitrate_kbps,
            artist: meta.artist,
            album: meta.album,
            title: meta.title,
        }),
        Err(crate::preview_client::WorkerError::Unavailable) => read_audio_props_in_process(path),
        Err(_) => None,
    }
}

fn read_audio_props_in_process(path: &Path) -> Option<AudioMeta> {
    use lofty::file::{AudioFile as _, TaggedFileExt as _};
    use lofty::tag::Accessor as _;
    const MAX_AUDIO_BYTES: u64 = 512 << 20;
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_AUDIO_BYTES {
        return None;
    }
    let tagged = lofty::read_from_path(path).ok()?;
    let props = tagged.properties();
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
    Some(AudioMeta {
        duration_ms: props.duration().as_millis() as u64,
        bitrate_kbps: props.audio_bitrate(),
        artist: tag.and_then(|t| t.artist().map(|s| s.into_owned())),
        album: tag.and_then(|t| t.album().map(|s| s.into_owned())),
        title: tag.and_then(|t| t.title().map(|s| s.into_owned())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_freedesktop_trashinfo() {
        let info = parse_trashinfo(
            "[Trash Info]\nPath=/home/user/My%20Docs/%D0%BF%D1%80%D0%B8%D0%B2%D0%B5%D1%82.txt\nDeletionDate=2026-11-30T01:00:00\n",
            Path::new("/home/user/.local/share/Trash"),
        )
        .unwrap();
        assert_eq!(info.original_path, PathBuf::from("/home/user/My Docs/привет.txt"));
        assert_eq!(info.deletion_date, "2026-11-30T01:00:00");
    }

    #[test]
    fn discovers_local_cloud_dirs() {
        let tmp = std::env::temp_dir().join(format!("folderfox-cloud-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Nextcloud")).unwrap();
        std::fs::create_dir_all(tmp.join("Dropbox")).unwrap();
        let found = discover_local_cloud_dirs(&tmp);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].0, "Nextcloud");
        assert_eq!(found[1].0, "Dropbox");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
