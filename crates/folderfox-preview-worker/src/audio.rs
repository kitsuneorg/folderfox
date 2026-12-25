//! Isolated audio tag and cover-art parsing (`lofty`) inside
//! `folderfox-preview-worker`.
//!
//! Returns structured raw metadata so the host localizes every label, and
//! optional BGRA8 cover art bounded by `cover_max_side` and the protocol
//! pixel caps.

use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use folderfox_preview_protocol::{AudioMeta, ErrorCode, MAX_RASTER_DIM, checked_rgba_len};
use image::ImageDecoder as _;
use lofty::picture::PictureType;
use lofty::prelude::*;

/// Largest audio file accepted for preview.
const MAX_AUDIO_BYTES: u64 = 512 << 20;
/// Covers larger than this are ignored (hostile or absurd tags).
const MAX_COVER_BYTES: usize = 32 << 20;
/// Never decode cover art above this side (keeps pixels within the protocol cap).
const MAX_COVER_SIDE: u32 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioError {
    pub code: ErrorCode,
    pub message: String,
}

impl AudioError {
    fn corrupt(message: impl Into<String>) -> Self {
        Self { code: ErrorCode::Corrupt, message: message.into() }
    }

    fn limit(message: impl Into<String>) -> Self {
        Self { code: ErrorCode::LimitExceeded, message: message.into() }
    }
}

impl std::fmt::Display for AudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AudioError {}

fn damaged() -> AudioError {
    AudioError::corrupt("файл повреждён или не поддерживается")
}

fn trim_tag(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().chars().take(512).collect::<String>())
        .filter(|s| !s.is_empty())
}

fn image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 << 20);
    limits
}

/// Decodes embedded cover bytes to BGRA8, downscaled to fit `max_side`.
/// Corrupt or oversized covers are simply omitted, matching the legacy reader.
fn cover_bgra(data: &[u8], max_side: u32) -> Option<(u32, u32, Vec<u8>)> {
    let max_side = max_side.clamp(1, MAX_COVER_SIDE.min(MAX_RASTER_DIM));
    let mut reader = image::ImageReader::new(Cursor::new(data)).with_guessed_format().ok()?;
    reader.limits(image_limits());
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
    if orientation != image::metadata::Orientation::NoTransforms {
        img.apply_orientation(orientation);
    }
    if img.width() > max_side || img.height() > max_side {
        img = img.thumbnail(max_side, max_side);
    }
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let expected = checked_rgba_len(w, h).ok()?;
    let mut px = rgba.into_raw();
    if px.len() != expected {
        return None;
    }
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Some((w, h, px))
}

/// Reads audio metadata and optional BGRA8 cover art from `path`.
pub fn inspect(
    path: &Path,
    cover_max_side: u32,
) -> Result<(AudioMeta, Option<(u32, u32, Vec<u8>)>), AudioError> {
    let result = catch_unwind(AssertUnwindSafe(|| inspect_inner(path, cover_max_side)));
    result.unwrap_or_else(|_| Err(damaged()))
}

fn inspect_inner(
    path: &Path,
    cover_max_side: u32,
) -> Result<(AudioMeta, Option<(u32, u32, Vec<u8>)>), AudioError> {
    let meta = std::fs::metadata(path).map_err(|e| AudioError::corrupt(e.to_string()))?;
    if !meta.is_file() {
        return Err(damaged());
    }
    if meta.len() > MAX_AUDIO_BYTES {
        return Err(AudioError::limit("Файл слишком большой для предпросмотра"));
    }
    let file = lofty::read_from_path(path)
        .map_err(|e| AudioError::corrupt(format!("Не удалось прочитать аудиофайл: {e}")))?;
    let p = file.properties();
    let secs = p.duration().as_secs();
    let duration_secs = (secs > 0 || !p.duration().is_zero()).then_some(secs);
    let tag = file.primary_tag().or_else(|| file.first_tag());
    let mut meta = AudioMeta {
        duration_secs,
        bitrate_kbps: p.audio_bitrate().or_else(|| p.overall_bitrate()),
        sample_rate_hz: p.sample_rate(),
        channels: p.channels(),
        bit_depth: p.bit_depth(),
        title: None,
        artist: None,
        album: None,
        year: None,
        genre: None,
        track: None,
        format: path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase().chars().take(64).collect()),
    };
    let mut cover = None;
    if let Some(t) = tag {
        meta.title = trim_tag(t.title().map(|s| s.into_owned()));
        meta.artist = trim_tag(t.artist().map(|s| s.into_owned()));
        meta.album = trim_tag(t.album().map(|s| s.into_owned()));
        meta.year = t
            .date()
            .map(|d| u32::from(d.year))
            .filter(|y| *y != 0);
        meta.genre = trim_tag(t.genre().map(|s| s.into_owned()));
        meta.track = t.track();

        let pics = t.pictures();
        let pick = pics
            .iter()
            .find(|p| p.pic_type() == PictureType::CoverFront)
            .or_else(|| pics.first());
        if cover_max_side > 0
            && let Some(pic) = pick.filter(|p| p.data().len() <= MAX_COVER_BYTES)
        {
            cover = cover_bgra(pic.data(), cover_max_side);
        }
    }
    Ok((meta, cover))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.wav");
        std::fs::write(&p, wav()).unwrap();
        let (meta, cover) = inspect(&p, 4096).unwrap();
        assert!(cover.is_none());
        assert_eq!(meta.duration_secs, Some(1));
        assert_eq!(meta.sample_rate_hz, Some(8000));
        assert_eq!(meta.channels, Some(1));
        assert_eq!(meta.bit_depth, Some(8));
        assert_eq!(meta.format.as_deref(), Some("wav"));
    }

    #[test]
    fn corrupt_inputs_return_clean_errors() {
        let dir = tempfile::tempdir().unwrap();
        for (name, data) in [
            ("garbage.mp3", &b"definitely not audio data here"[..]),
            ("truncated.flac", &b"fLaC\x00\x00"[..]),
            ("empty.ogg", &b""[..]),
        ] {
            let p = dir.path().join(name);
            std::fs::write(&p, data).unwrap();
            let res = inspect(&p, 256);
            assert!(res.is_err(), "{name} should fail cleanly");
            assert!(!res.unwrap_err().message.is_empty(), "{name}");
        }
        let err = inspect(&dir.path().join("missing.mp3"), 64).unwrap_err();
        assert_eq!(err.code, ErrorCode::Corrupt);
    }
}
