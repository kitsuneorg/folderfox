//! Rotates image files 90° clockwise or counter-clockwise (atomic replace).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Rotates an image file by 90° clockwise (`cw == true`) or counter-clockwise.
pub fn rotate_90(path: &Path, cw: bool) -> Result<(), String> {
    let fmt = image::ImageFormat::from_path(path).map_err(|e| crate::i18n::trf("Неизвестный формат: {}", &[&e]))?;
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
    let _ = out.flush();
    drop(out);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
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
