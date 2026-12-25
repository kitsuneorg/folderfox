//! Audio files: properties and tags through `lofty`, plus the cover picture.

use crate::i18n::{tr, trf};
use folderfox_preview_protocol::AudioMeta;
use std::path::Path;

use lofty::picture::PictureType;
use lofty::prelude::*;

use super::{Bgra, Info, rgba_to_bgra};

pub const EXTS: &[&str] = &[
    "mp3", "flac", "ogg", "oga", "opus", "m4a", "m4b", "aac", "wav", "wv", "ape", "aiff", "aif", "mpc", "spx",
];

/// Covers larger than this are ignored (hostile or absurd tags).
const MAX_COVER_BYTES: usize = 32 << 20;

fn hms(secs: u64) -> String {
    format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

/// Label/value rows for the preview details built from raw worker metadata.
fn info_from_meta(meta: AudioMeta) -> Info {
    let mut info = Info::new();
    if let Some(secs) = meta.duration_secs {
        info.push((tr("Длительность").into(), hms(secs)));
    }
    if let Some(b) = meta.bitrate_kbps {
        info.push((tr("Битрейт").into(), trf("{} кбит/с", &[&b])));
    }
    if let Some(r) = meta.sample_rate_hz {
        info.push((tr("Частота").into(), trf("{} Гц", &[&r])));
    }
    if let Some(c) = meta.channels {
        let name = match c {
            1 => tr("моно").to_string(),
            2 => tr("стерео").to_string(),
            n => format!("{n}"),
        };
        info.push((tr("Каналы").into(), name));
    }
    if let Some(d) = meta.bit_depth {
        info.push((tr("Битность").into(), trf("{} бит", &[&d])));
    }
    let mut put = |label: &str, v: Option<String>| {
        if let Some(v) = v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            info.push((label.into(), v));
        }
    };
    put(tr("Название"), meta.title);
    put(tr("Исполнитель"), meta.artist);
    put(tr("Альбом"), meta.album);
    put(tr("Год"), meta.year.map(|y| y.to_string()).filter(|y| y != "0"));
    put(tr("Жанр"), meta.genre);
    put(tr("Номер трека"), meta.track.map(|n| n.to_string()));
    info
}

pub fn load(path: &Path) -> Result<(Info, Option<Bgra>), String> {
    match crate::preview_client::inspect_audio(path, crate::viewers::FULL_SIDE) {
        Ok((meta, cover)) => Ok((info_from_meta(meta), cover)),
        Err(crate::preview_client::WorkerError::Unavailable) => load_in_process(path),
        Err(e) => Err(e.to_string()),
    }
}

fn load_in_process(path: &Path) -> Result<(Info, Option<Bgra>), String> {
    const MAX_AUDIO_BYTES: u64 = 512 << 20;
    let meta = std::fs::metadata(path)
        .map_err(|e| trf("Не удалось прочитать аудиофайл: {}", &[&crate::i18n::say(&e)]))?;
    if meta.len() > MAX_AUDIO_BYTES {
        return Err(tr("Файл слишком большой для предпросмотра").to_string());
    }
    let file = lofty::read_from_path(path).map_err(|e| trf("Не удалось прочитать аудиофайл: {}", &[&crate::i18n::say(&e)]))?;
    let mut info = Info::new();
    let p = file.properties();
    let secs = p.duration().as_secs();
    if secs > 0 || !p.duration().is_zero() {
        info.push((tr("Длительность").into(), hms(secs)));
    }
    if let Some(b) = p.audio_bitrate().or_else(|| p.overall_bitrate()) {
        info.push((tr("Битрейт").into(), trf("{} кбит/с", &[&b])));
    }
    if let Some(r) = p.sample_rate() {
        info.push((tr("Частота").into(), trf("{} Гц", &[&r])));
    }
    if let Some(c) = p.channels() {
        let name = match c {
            1 => tr("моно").to_string(),
            2 => tr("стерео").to_string(),
            n => format!("{n}"),
        };
        info.push((tr("Каналы").into(), name));
    }
    if let Some(d) = p.bit_depth() {
        info.push((tr("Битность").into(), trf("{} бит", &[&d])));
    }

    let tag = file.primary_tag().or_else(|| file.first_tag());
    let mut cover = None;
    if let Some(t) = tag {
        let mut put = |label: &str, v: Option<String>| {
            if let Some(v) = v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                info.push((label.into(), v));
            }
        };
        put(tr("Название"), t.title().map(|s| s.into_owned()));
        put(tr("Исполнитель"), t.artist().map(|s| s.into_owned()));
        put(tr("Альбом"), t.album().map(|s| s.into_owned()));
        put(tr("Год"), t.date().map(|d| d.year.to_string()).filter(|y| y != "0"));
        put(tr("Жанр"), t.genre().map(|s| s.into_owned()));
        put(tr("Номер трека"), t.track().map(|n| n.to_string()));

        let pics = t.pictures();
        let pick = pics.iter().find(|p| p.pic_type() == PictureType::CoverFront).or_else(|| pics.first());
        if let Some(pic) = pick.filter(|p| p.data().len() <= MAX_COVER_BYTES)
            && let Ok(img) = super::util::decode_image_bytes(pic.data()) {
                cover = Some(rgba_to_bgra(img.to_rgba8()));
            }
    }
    Ok((info, cover))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_format() {
        assert_eq!(hms(3725), "1:02:05");
        assert_eq!(hms(59), "0:00:59");
    }

    /// A minimal 8-bit mono PCM WAV, one second at 8 kHz.
    fn wav() -> Vec<u8> {
        let data = vec![128u8; 8000];
        let mut f = b"RIFF".to_vec();
        f.extend((36 + data.len() as u32).to_le_bytes());
        f.extend(b"WAVEfmt ");
        f.extend(16u32.to_le_bytes());
        f.extend(1u16.to_le_bytes()); // PCM
        f.extend(1u16.to_le_bytes()); // mono
        f.extend(8000u32.to_le_bytes());
        f.extend(8000u32.to_le_bytes());
        f.extend(1u16.to_le_bytes());
        f.extend(8u16.to_le_bytes());
        f.extend(b"data");
        f.extend((data.len() as u32).to_le_bytes());
        f.extend(data);
        f
    }

    #[test]
    fn wav_properties() {
        let dir = std::env::temp_dir().join(format!("folderfox-audio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.wav");
        std::fs::write(&p, wav()).unwrap();
        let (info, cover) = load(&p).unwrap();
        assert!(cover.is_none());
        assert!(info.contains(&("Длительность".into(), "0:00:01".into())));
        assert!(info.contains(&("Частота".into(), "8000 Гц".into())));
        assert!(info.contains(&("Каналы".into(), "моно".into())));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn garbage_is_error() {
        let dir = std::env::temp_dir().join(format!("folderfox-audio-g-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.mp3");
        std::fs::write(&p, b"definitely not audio data here").unwrap();
        assert!(load(&p).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
