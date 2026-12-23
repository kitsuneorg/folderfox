//! Rotates image files 90° clockwise or counter-clockwise (atomic replace).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Rotates an image file by 90° clockwise (`cw == true`) or counter-clockwise.
pub fn rotate_90(path: &Path, cw: bool) -> Result<(), String> {
    rotate_with(path, cw, |p| crate::ops::trash_paths(&[p.to_path_buf()]))
}

fn rotate_with(
    path: &Path,
    cw: bool,
    to_trash: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let fmt = image::ImageFormat::from_path(path).map_err(|e| crate::i18n::trf("Неизвестный формат: {}", &[&e]))?;
    if is_multi_frame(path, fmt) {
        return Err(crate::i18n::tr("Поворот анимированных и многокадровых изображений не поддерживается").into());
    }
    // Size/memory limits and the shared decode budget are applied here.
    let (img, _) = crate::viewers::util::decode_image_path(path)
        .map_err(|e| crate::i18n::trf("Не удалось открыть изображение: {}", &[&crate::i18n::say(&e)]))?;
    let rotated = if cw { img.rotate90() } else { img.rotate270() };

    let (mut out, tmp) = create_temp_file(path).map_err(|e| e.to_string())?;
    use image::ImageEncoder as _;
    let res = if fmt == image::ImageFormat::Jpeg {
        let rgb = rotated.to_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95)
            .write_image(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8)
    } else {
        rotated.write_to(&mut out, fmt)
    };
    if let Err(e) = res {
        drop(out);
        let _ = std::fs::remove_file(&tmp);
        return Err(crate::i18n::trf("Не удалось сохранить изображение: {}", &[&crate::i18n::say(&e)]));
    }
    let synced = out.flush().and_then(|()| out.sync_all());
    drop(out);
    if let Err(e) = synced {
        let _ = std::fs::remove_file(&tmp);
        return Err(crate::i18n::trf("Не удалось сохранить изображение: {}", &[&crate::i18n::say(&e)]));
    }
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }

    // Never replace the original in place: put it in Trash first, or keep a
    // sibling backup when Trash is unavailable, then move the synced temp file
    // into place. A failed final rename always leaves the original preserved.
    match to_trash(path) {
        Ok(()) => std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("{}: {e}", path.display())
        }),
        Err(_) => {
            let backup = backup_path(path);
            std::fs::rename(path, &backup).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("{}: {e}", path.display())
            })?;
            match std::fs::rename(&tmp, path) {
                Ok(()) => Ok(()),
                Err(e) => {
                    let _ = std::fs::rename(&backup, path);
                    let _ = std::fs::remove_file(&tmp);
                    Err(format!("{}: {e}", path.display()))
                }
            }
        }
    }
}

/// True for animated GIF/WebP and multi-page TIFF: rotating those by
/// re-encoding the first frame would destroy the animation or extra pages.
fn is_multi_frame(path: &Path, fmt: image::ImageFormat) -> bool {
    match fmt {
        image::ImageFormat::Gif => std::fs::read(path).is_ok_and(|bytes| gif_is_multi_frame(&bytes)),
        image::ImageFormat::WebP => std::fs::read(path).is_ok_and(|bytes| webp_is_animated(&bytes)),
        image::ImageFormat::Tiff => std::fs::read(path).is_ok_and(|bytes| tiff_is_multi_page(&bytes)),
        _ => false,
    }
}

fn gif_is_multi_frame(data: &[u8]) -> bool {
    if data.len() < 13 || !(data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
        return false;
    }
    let packed = data[10];
    let mut pos = 13usize;
    if packed & 0x80 != 0 {
        pos = pos.saturating_add(3usize << ((packed & 0x07) as usize + 1));
    }
    let mut frames = 0usize;
    while pos < data.len() {
        match data[pos] {
            0x3B => break,
            0x2C => {
                frames += 1;
                if frames > 1 {
                    return true;
                }
                // Image separator followed by a 9-byte descriptor; packed is the last byte.
                if pos + 10 > data.len() {
                    break;
                }
                let local_packed = data[pos + 9];
                pos += 10;
                if local_packed & 0x80 != 0 {
                    pos = pos.saturating_add(3usize << ((local_packed & 0x07) as usize + 1));
                }
                // LZW minimum code size, then data sub-blocks.
                if pos >= data.len() {
                    break;
                }
                pos = skip_gif_sub_blocks(data, pos + 1);
            }
            0x21 => {
                // Extension Introducer + label, then data sub-blocks.
                if pos + 2 > data.len() {
                    break;
                }
                pos = skip_gif_sub_blocks(data, pos + 2);
            }
            _ => break,
        }
    }
    false
}

fn skip_gif_sub_blocks(data: &[u8], mut pos: usize) -> usize {
    loop {
        if pos >= data.len() {
            return data.len();
        }
        let len = data[pos] as usize;
        pos += 1;
        if len == 0 {
            return pos;
        }
        pos = pos.saturating_add(len);
    }
}

fn webp_is_animated(data: &[u8]) -> bool {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return false;
    }
    let mut pos = 12usize;
    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let len = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        if id == b"ANIM" || id == b"ANMF" {
            return true;
        }
        pos = pos.saturating_add(8).saturating_add(len).saturating_add(len & 1);
    }
    false
}

fn tiff_is_multi_page(data: &[u8]) -> bool {
    if data.len() < 8 {
        return false;
    }
    let little = match &data[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return false,
    };
    let u16_at = |off: usize| -> Option<u16> {
        let b = data.get(off..off.checked_add(2)?)?;
        Some(if little { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) })
    };
    let u32_at = |off: usize| -> Option<u32> {
        let b = data.get(off..off.checked_add(4)?)?;
        Some(if little {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };
    let u64_at = |off: usize| -> Option<u64> {
        let b = data.get(off..off.checked_add(8)?)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Some(if little { u64::from_le_bytes(a) } else { u64::from_be_bytes(a) })
    };
    match u16_at(2) {
        Some(42) => {
            let mut off = u32_at(4).unwrap_or(0) as usize;
            let mut pages = 0usize;
            for _ in 0..1024 {
                if off == 0 {
                    break;
                }
                let Some(count) = u16_at(off).map(|v| v as usize) else { break };
                pages += 1;
                if pages > 1 {
                    return true;
                }
                let Some(next_off) = off
                    .checked_add(2)
                    .and_then(|x| x.checked_add(count.checked_mul(12)?))
                else {
                    break;
                };
                off = u32_at(next_off).unwrap_or(0) as usize;
            }
            false
        }
        Some(43) => {
            // BigTIFF: count and next offset are 8-byte, entries are 20-byte.
            if data.len() < 16 {
                return false;
            }
            let mut off = u64_at(8).unwrap_or(0) as usize;
            let mut pages = 0usize;
            for _ in 0..1024 {
                if off == 0 {
                    break;
                }
                let Some(count) = u64_at(off).map(|v| v as usize) else { break };
                pages += 1;
                if pages > 1 {
                    return true;
                }
                let Some(next_off) = off
                    .checked_add(8)
                    .and_then(|x| x.checked_add(count.checked_mul(20)?))
                else {
                    break;
                };
                off = u64_at(next_off).unwrap_or(0) as usize;
            }
            false
        }
        _ => false,
    }
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn create_temp_file(path: &Path) -> std::io::Result<(std::fs::File, PathBuf)> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    for _ in 0..1000 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".folderfox-rot-{}-{seq}.tmp", std::process::id()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        match opts.open(&tmp) {
            Ok(f) => return Ok((f, tmp)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free temp file"))
}

fn backup_path(path: &Path) -> PathBuf {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{name}.folderfox-backup-{}-{seq}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_png(path: &Path, w: u32, h: u32) {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([10, 20, 30]));
        img.save(path).unwrap();
    }

    fn write_gif(path: &Path, frames: usize) {
        let file = std::fs::File::create(path).unwrap();
        let mut enc = image::codecs::gif::GifEncoder::new(file);
        for _ in 0..frames {
            let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]));
            enc.encode_frame(image::Frame::new(img)).unwrap();
        }
    }

    fn push_ifd(buf: &mut Vec<u8>, pixel_offset: u32, next_ifd: u32) {
        fn entry(buf: &mut Vec<u8>, tag: u16, ty: u16, value: u32) {
            buf.extend_from_slice(&tag.to_le_bytes());
            buf.extend_from_slice(&ty.to_le_bytes());
            buf.extend_from_slice(&1u32.to_le_bytes());
            if ty == 3 {
                buf.extend_from_slice(&(value as u16).to_le_bytes());
                buf.extend_from_slice(&[0, 0]);
            } else {
                buf.extend_from_slice(&value.to_le_bytes());
            }
        }
        buf.extend_from_slice(&9u16.to_le_bytes());
        entry(buf, 256, 3, 1); // ImageWidth
        entry(buf, 257, 3, 1); // ImageLength
        entry(buf, 258, 3, 8); // BitsPerSample
        entry(buf, 259, 3, 1); // Compression: none
        entry(buf, 262, 3, 1); // Photometric: BlackIsZero
        entry(buf, 273, 4, pixel_offset); // StripOffsets
        entry(buf, 277, 3, 1); // SamplesPerPixel
        entry(buf, 278, 4, 1); // RowsPerStrip
        entry(buf, 279, 4, 1); // StripByteCounts
        buf.extend_from_slice(&next_ifd.to_le_bytes());
    }

    /// Minimal two-page little-endian uncompressed grayscale TIFF.
    fn multi_page_tiff() -> Vec<u8> {
        let mut buf = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
        push_ifd(&mut buf, 122, 124);
        assert_eq!(buf.len(), 122);
        buf.push(1);
        buf.push(0);
        assert_eq!(buf.len(), 124);
        push_ifd(&mut buf, 238, 0);
        assert_eq!(buf.len(), 238);
        buf.push(2);
        buf
    }

    #[test]
    fn refuses_multi_frame_gif() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("anim.gif");
        write_gif(&file, 2);
        let before = std::fs::read(&file).unwrap();
        let err = rotate_with(&file, true, |_| panic!("must refuse before trash")).unwrap_err();
        assert!(err.contains("не поддерживается"), "{err}");
        assert_eq!(std::fs::read(&file).unwrap(), before);
    }

    #[test]
    fn refuses_multi_page_tiff() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("multi.tiff");
        let bytes = multi_page_tiff();
        std::fs::write(&file, &bytes).unwrap();
        let err = rotate_with(&file, true, |_| panic!("must refuse before trash")).unwrap_err();
        assert!(err.contains("не поддерживается"), "{err}");
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
    }

    #[test]
    fn rotates_via_synced_temp_and_keeps_original_in_trash_or_backup() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("photo.png");
        write_png(&file, 3, 2);
        let before = std::fs::read(&file).unwrap();
        let trashed = std::cell::RefCell::new(Vec::new());
        rotate_with(&file, true, |p| {
            trashed.borrow_mut().push(p.to_path_buf());
            std::fs::rename(p, dir.path().join("trashed.png")).map_err(|e| e.to_string())
        })
        .unwrap();
        assert_eq!(trashed.borrow().as_slice(), &[file.clone()]);
        assert_eq!(image::image_dimensions(&file).unwrap(), (2, 3));
        assert_eq!(std::fs::read(dir.path().join("trashed.png")).unwrap(), before);
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!names.iter().any(|n| n.starts_with(".folderfox-rot-")), "{names:?}");
        assert!(!names.iter().any(|n| n.contains(".folderfox-backup-")), "{names:?}");

        // When Trash is unavailable, a sibling backup preserves the original.
        let file2 = dir.path().join("photo2.png");
        write_png(&file2, 3, 2);
        let before2 = std::fs::read(&file2).unwrap();
        rotate_with(&file2, false, |_| Err("trash unavailable".into())).unwrap();
        assert_eq!(image::image_dimensions(&file2).unwrap(), (2, 3));
        let backup = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("photo2.png.folderfox-backup-"))
            .expect("backup file kept when trash fails");
        assert_eq!(std::fs::read(backup).unwrap(), before2);
    }
}
