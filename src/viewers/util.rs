//! Shared helpers for format readers: bounded reads, pixel conversions,
//! EXIF-aware image decoding, and duration formatting.

use std::path::Path;

use image::ImageDecoder as _;

use super::{Bgra, FULL_SIDE};

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn decodes_wait_for_room_in_the_budget() {
        let big = reserve(DECODE_BUDGET - 10);
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let waiter = {
            let done = done.clone();
            std::thread::spawn(move || {
                let _second = reserve(100);
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!done.load(std::sync::atomic::Ordering::SeqCst), "waits while the budget is full");
        drop(big);
        waiter.join().unwrap();
        assert!(done.load(std::sync::atomic::Ordering::SeqCst));
        // Alone, even more than the budget runs (other tests decode too:
        // the total is not checked).
        drop(reserve(DECODE_BUDGET * 2));
    }
}

fn image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 << 20);
    limits
}

/// Decodes an embedded JPEG buffer with `image_limits()` and the global `DECODE_BUDGET`.
pub(crate) fn decode_jpeg_bytes(bytes: &[u8]) -> Result<image::DynamicImage, String> {
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Jpeg);
    reader.limits(image_limits());
    let decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let _reserved = reserve_for(&decoder);
    image::DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())
}

/// Decodes an image file with size/memory limits and applies EXIF orientation.
/// Returns `(image, optional_orientation_note)`.
pub fn decode_image_path(path: &Path) -> Result<(image::DynamicImage, Option<String>), String> {
    calm(|| decode_path(path).map(|(img, note, _)| (img, note)))
}

/// A thumbnail of the image file: the full picture is held (and counted in
/// the budget) only until it is made small.
pub fn thumbnail_path(path: &Path, max_side: u32) -> Result<Bgra, String> {
    calm(|| decode_path(path).map(|(img, _, _held)| dynamic_to_bgra(img, max_side)))
}

/// Runs a decoder; its panic over a damaged file is an error like others.
pub fn calm<T>(decode: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode))
        .unwrap_or_else(|_| Err(crate::i18n::tr("файл повреждён или не поддерживается").into()))
}

/// Memory of the images being decoded at once, by all threads together: a
/// photo takes width × height × 4 bytes before it is made small, and eight
/// thumbnails of big photos at a time would take gigabytes.
const DECODE_BUDGET: u64 = 512 << 20;
static DECODING: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
static DECODED: std::sync::Condvar = std::sync::Condvar::new();

/// A share of [`DECODE_BUDGET`], given back when dropped.
struct Reserved(u64);

/// Waits until `bytes` fit in the budget; one decode alone always may run.
fn reserve(bytes: u64) -> Reserved {
    let mut used = DECODING.lock().unwrap_or_else(|e| e.into_inner());
    while *used > 0 && *used + bytes > DECODE_BUDGET {
        used = DECODED.wait(used).unwrap_or_else(|e| e.into_inner());
    }
    *used += bytes;
    Reserved(bytes)
}

impl Drop for Reserved {
    fn drop(&mut self) {
        let mut used = DECODING.lock().unwrap_or_else(|e| e.into_inner());
        *used = used.saturating_sub(self.0);
        DECODED.notify_all();
    }
}

/// Its share of the budget for the image it is about to make.
fn reserve_for(decoder: &impl image::ImageDecoder) -> Reserved {
    let (w, h) = decoder.dimensions();
    // No more than one decoder may take (the limits above).
    reserve((u64::from(w) * u64::from(h) * 4).min(256 << 20))
}

fn decode_path(path: &Path) -> Result<(image::DynamicImage, Option<String>, Reserved), String> {
    use image::ImageDecoder as _;
    crate::photo_codecs::register();
    let mut reader = image::ImageReader::open(path).map_err(|e| e.to_string())?.with_guessed_format().map_err(|e| e.to_string())?;
    reader.limits(image_limits());
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let reserved = reserve_for(&decoder);
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    let note = match orientation {
        image::metadata::Orientation::NoTransforms => None,
        other => {
            img.apply_orientation(other);
            Some(format!("{other:?}"))
        }
    };
    Ok((img, note, reserved))
}

/// Decodes in-memory image bytes with explicit allocation limits and EXIF orientation.
pub fn decode_image_bytes(bytes: &[u8]) -> Result<image::DynamicImage, String> {
    calm(|| decode_bytes(bytes))
}

fn decode_bytes(bytes: &[u8]) -> Result<image::DynamicImage, String> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().map_err(|e| e.to_string())?;
    reader.limits(image_limits());
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let _reserved = reserve_for(&decoder);
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    if orientation != image::metadata::Orientation::NoTransforms {
        img.apply_orientation(orientation);
    }
    Ok(img)
}

/// Converts a `DynamicImage` to top-down straight-alpha BGRA scaled to `max_side`.
pub fn dynamic_to_bgra(img: image::DynamicImage, max_side: u32) -> Bgra {
    let img = if img.width() > max_side || img.height() > max_side {
        img.thumbnail(max_side, max_side)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut px = rgba.into_raw();
    swap_rb_in_place(&mut px);
    (w, h, px)
}

/// RGBA8 (straight alpha) to `Bgra`, scaled down to fit `FULL_SIDE`.
pub fn rgba_to_bgra(img: image::RgbaImage) -> Bgra {
    let img = if img.width() > FULL_SIDE || img.height() > FULL_SIDE {
        image::DynamicImage::ImageRgba8(img).thumbnail(FULL_SIDE, FULL_SIDE).to_rgba8()
    } else {
        img
    };
    let (w, h) = img.dimensions();
    let mut px = img.into_raw();
    swap_rb_in_place(&mut px);
    (w, h, px)
}

/// Composites straight RGBA over opaque white into opaque BGRA.
#[allow(dead_code)]
pub fn rgba_over_white_to_bgra(w: u32, h: u32, mut px: Vec<u8>) -> Result<Bgra, String> {
    if w == 0 || h == 0 {
        return Err("empty image".into());
    }
    let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)).ok_or("image too large")?;
    if px.len() < expected {
        return Err("truncated pixel buffer".into());
    }
    px.truncate(expected);
    for p in px.as_chunks_mut::<4>().0 {
        let a = p[3] as u16;
        let inv = 255 - a;
        let r = ((p[0] as u16 * a + 255 * inv) / 255) as u8;
        let g = ((p[1] as u16 * a + 255 * inv) / 255) as u8;
        let b = ((p[2] as u16 * a + 255 * inv) / 255) as u8;
        p[0] = b;
        p[1] = g;
        p[2] = r;
        p[3] = 255;
    }
    Ok((w, h, px))
}

/// Un-premultiplies RGBA pixels in-place and swaps R/B to straight BGRA.
#[allow(dead_code)]
pub fn premul_rgba_to_bgra(w: u32, h: u32, mut px: Vec<u8>) -> Bgra {
    for p in px.as_chunks_mut::<4>().0 {
        let a = p[3] as u32;
        if a == 0 {
            p[0] = 0;
            p[1] = 0;
            p[2] = 0;
        } else {
            let (r, g, b) = if a < 255 {
                let un = |v: u8| ((v as u32 * 255 + a / 2) / a).min(255) as u8;
                (un(p[0]), un(p[1]), un(p[2]))
            } else {
                (p[0], p[1], p[2])
            };
            p[0] = b;
            p[1] = g;
            p[2] = r;
        }
    }
    (w, h, px)
}

/// Swaps R and B channels in-place for an RGBA/BGRA buffer.
pub fn swap_rb_in_place(px: &mut [u8]) {
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
}

/// Formats seconds as `"M:SS"` or `"H:MM:SS"`.
pub fn format_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".into();
    }
    let total = secs.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}
