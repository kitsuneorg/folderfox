//! Decoding for the preview pane: pictures and animations, sharp parts for the
//! loupe, files out of archives, the start of a text, media details.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::fs;
use crate::i18n::tr;
#[cfg(any(not(windows), test))]
use crate::i18n::trf;
use crate::preview_kinds::{PREVIEW_THUMB, TEXT_EXTS, TEXT_LIMIT, TEXT_LINES, is_text_name};
use crate::preview_thumbs::{imp, is_video};
use crate::viewers::{self, Bgra, Info};

/// Where the loupe gets a sharper picture than the one shown.
#[derive(Clone)]
pub enum Sharp {
    /// The whole picture, BGRA, larger than the one shown.
    Raster(Arc<image::RgbaImage>),
    Pdf(PathBuf, usize),
    /// A Word or PowerPoint page.
    Doc(PathBuf, usize),
    Svg(PathBuf),
    Figma(PathBuf),
    /// The system thumbnail asked for again, larger (videos: an ffmpeg frame).
    Thumb(PathBuf),
}

/// Splits what a reader returned into the picture shown (at most
/// `MAX_SIDE`) and, when larger, the whole one for the loupe.
pub fn split_picture(bgra: Bgra) -> (Bgra, Option<Sharp>) {
    let (w, h, px) = bgra;
    if w.max(h) <= viewers::MAX_SIDE {
        return ((w, h, px), None);
    }
    let Some(full) = image::RgbaImage::from_raw(w, h, px) else { return ((0, 0, Vec::new()), None) };
    // Channel order does not matter for scaling.
    let k = viewers::MAX_SIDE as f32 / w.max(h) as f32;
    let (nw, nh) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
    let shown = image::imageops::thumbnail(&full, nw, nh);
    let (sw, sh) = shown.dimensions();
    ((sw, sh, shown.into_raw()), Some(Sharp::Raster(Arc::new(full))))
}

/// Crops `r` (fractions) out of `img` and scales it to about `out`; the
/// region actually taken comes back with it (whole pixels).
fn crop_scale(img: &image::RgbaImage, r: [f32; 4], out: (u32, u32)) -> Result<(Bgra, [f32; 4]), String> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return Err(tr("Пустой рисунок").into());
    }
    let (wf, hf) = (w as f32, h as f32);
    let x0 = ((r[0] * wf).floor().max(0.) as u32).min(w - 1);
    let y0 = ((r[1] * hf).floor().max(0.) as u32).min(h - 1);
    let x1 = ((r[2] * wf).ceil() as u32).clamp(x0 + 1, w);
    let y1 = ((r[3] * hf).ceil() as u32).clamp(y0 + 1, h);
    let taken = [x0 as f32 / wf, y0 as f32 / hf, x1 as f32 / wf, y1 as f32 / hf];
    let (cw, ch) = (x1 - x0, y1 - y0);
    // Output pixels per source pixel, kept for the slightly larger region.
    let k = out.0 as f32 / ((r[2] - r[0]) * wf).max(1e-3);
    let (ow, oh) = (((cw as f32 * k).round() as u32).clamp(1, 8192), ((ch as f32 * k).round() as u32).clamp(1, 8192));
    let crop = image::imageops::crop_imm(img, x0, y0, cw, ch);
    use image::imageops::FilterType;
    // Far past 1:1 the pixels themselves are shown, crisp.
    let filter = if k >= 3. {
        FilterType::Nearest
    } else if k > 1. {
        FilterType::Triangle
    } else {
        FilterType::CatmullRom
    };
    let scaled = image::imageops::resize(&*crop, ow, oh, filter);
    Ok(((ow, oh, scaled.into_raw()), taken))
}

type WholeKey = (PathBuf, Option<SystemTime>, usize, &'static str);
static WHOLE: Mutex<Option<(WholeKey, u32, Arc<image::RgbaImage>)>> = Mutex::new(None);

/// Offloads the worker cache clear: the IPC can block up to `LIGHT_TIMEOUT`
/// and must never stall the UI thread when the preview closes.
fn clear_worker_caches_in_background() {
    use std::sync::{OnceLock, mpsc};
    static TX: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<()>(1);
        let _ = std::thread::Builder::new()
            .name("preview-cache-clear".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    viewers::pdf::clear_cache();
                    viewers::docrender::clear_cache();
                    viewers::svg::clear_cache();
                }
            });
        tx
    });
    // One queued clear is enough; a second request while a clear is already
    // pending is redundant.
    let _ = tx.try_send(());
}

/// Drops cached parsed PDF/SVG/DOCX documents and whole-page sharp bitmaps.
pub fn clear_all_caches() {
    *WHOLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    clear_worker_caches_in_background();
}

/// Renders `r` of the source into about `out` pixels.
pub fn render_sharp(src: &Sharp, r: [f32; 4], out: (u32, u32)) -> Result<(Bgra, [f32; 4]), String> {
    // Pages drawn whole at a larger size, the last one kept for panning.
    let whole = |path: &PathBuf, page: usize, kind: &'static str, render: &dyn Fn(u32) -> Result<Bgra, String>| {
        let side = ((out.0 as f32 / (r[2] - r[0]).max(1e-3)).max(out.1 as f32 / (r[3] - r[1]).max(1e-3)) as u32)
            .clamp(16, viewers::DETAIL_SIDE);
        // The file may have changed since: its time is part of the key.
        let key: WholeKey = (path.clone(), std::fs::metadata(path).and_then(|m| m.modified()).ok(), page, kind);
        let cached = WHOLE.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let img = match cached {
            Some((k, s, img)) if k == key && s >= side => img,
            _ => {
                let (w, h, px) = render(side)?;
                let img = Arc::new(image::RgbaImage::from_raw(w, h, px).ok_or(tr("Страница не отрисовалась"))?);
                *WHOLE.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, side, img.clone()));
                img
            }
        };
        crop_scale(&img, r, out)
    };
    match src {
        Sharp::Raster(full) => crop_scale(full, r, out),
        Sharp::Pdf(path, page) => viewers::pdf::render_region(path, *page, r, out.0, out.1).map(|b| (b, r)),
        Sharp::Svg(path) => viewers::svg::render_region(path, r, out.0, out.1).map(|b| (b, r)),
        Sharp::Doc(path, page) => whole(path, *page, "doc", &|side| viewers::docrender::render_page(path, *page, side)),
        Sharp::Figma(path) => whole(path, 0, "figma", &|side| viewers::figma::render(path, side).map(|(b, _)| b)),
        Sharp::Thumb(path) => whole(path, 0, "thumb", &|side| {
            #[cfg(windows)]
            if folderfox_win::syncroots::is_placeholder_path(path) {
                return Err(
                    tr("Файл хранится только в облаке (плейсхолдер) — предпросмотр пропущен без скачивания")
                        .to_string(),
                );
            }
            let side = side.max(PREVIEW_THUMB * 2);
            let frame = if is_video(path) { viewers::ffmpeg::frame(path, side) } else { None };
            let bitmap = frame.or_else(|| {
                let (tx, rx) = futures::channel::oneshot::channel();
                imp::request(path.clone(), side, tx);
                futures::executor::block_on(rx).ok().flatten()
            });
            bitmap.ok_or_else(|| tr("Страница не отрисовалась").to_string())
        }),
    }
}

/// Modern photo formats decoded in `folderfox-preview-worker`.
const MODERN_PHOTO_EXTS: &[&str] = &["jxl", "avif", "heic", "heif", "jp2", "j2k", "jpx", "jpf", "j2c", "jpc"];

pub fn is_modern_photo_ext(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| MODERN_PHOTO_EXTS.contains(&e.to_string_lossy().to_ascii_lowercase().as_str()))
}

/// Modern photo by extension or by content sniffing (a renamed JXL/HEIF/AVIF
/// file must still stay in the isolated worker). Blocking file I/O: call from
/// background threads only; Windows cloud placeholders are never opened.
pub fn is_modern_photo(path: &Path) -> bool {
    if is_modern_photo_ext(path) {
        return true;
    }
    #[cfg(windows)]
    if folderfox_win::syncroots::is_placeholder_path(path) {
        return false;
    }
    crate::photo_codecs::is_modern_photo_file(path)
}

/// Error kind of the picture decoder in `Kind::Image`.
pub enum ImageLoadError {
    /// Superseded by a newer preview request.
    Stale,
    /// Show a thumbnail with these details instead.
    Thumb(Info),
    /// Worker failed on a modern photo: report the error, never decode it here.
    Worker(String),
}

/// A picture file decoded: frames with delays, its details and, when it is
/// larger than shown, the whole picture for the loupe.
pub fn decode_image(path: &Path) -> Result<(Vec<image::Frame>, Info, Option<Sharp>), String> {
    if let Some((frames, info)) = decode_animated_image(path) {
        return Ok((frames, info, None));
    }
    let (decoded, orient) = viewers::util::decode_image_path(path)?;
    let (w, h) = (decoded.width(), decoded.height());
    let mut info = vec![(tr("Разрешение").into(), format!("{w} × {h}"))];
    if let Some(note) = orient {
        info.push((tr("Поворот EXIF").into(), note));
    }
    let (shown, sharp) = split_picture(viewers::rgba_to_bgra(decoded.into_rgba8()));
    let (sw, sh, px) = shown;
    let frames = image::RgbaImage::from_raw(sw, sh, px).map(|b| vec![image::Frame::new(b)]).unwrap_or_default();
    Ok((frames, info, sharp))
}

/// Unpacks `inner` of the archive `arc` into FolderFox's temporary folder (once
/// per archive version) and returns the file.
pub fn unpack_for_preview(arc: &Path, inner: &str, limit: u64) -> Result<PathBuf, String> {
    use std::hash::{Hash as _, Hasher as _};
    static SWEEP: std::sync::Once = std::sync::Once::new();
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    // The user's own cache folder, not the shared temp: nobody else can
    // put files there for the preview to pick up.
    let base = dirs::cache_dir().ok_or(tr("Нет папки для временных файлов"))?.join("FolderFox").join("preview");
    let root = base.join(std::process::id().to_string());
    SWEEP.call_once(|| sweep_previews(&base, &root));
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    // Marks the folder as in use for other FolderFox runs sweeping.
    let _ = std::fs::write(root.join(".alive"), b"");
    let mtime = std::fs::metadata(arc).and_then(|m| m.modified()).ok();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (arc, mtime, inner).hash(&mut hasher);
    let dir = root.join(format!("{:016x}", hasher.finish()));
    let raw_name = inner.rsplit(['/', '\\']).next().unwrap_or(inner);
    let safe_name = Path::new(raw_name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != ".." && !n.contains(['/', '\\', ':']))
        .unwrap_or("preview.bin");
    let out = dir.join(safe_name);
    if out.is_file() {
        return Ok(out);
    }
    // Into a folder of its own first: a file appears only when complete.
    let part = dir.join(format!(".part{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&part).map_err(|e| e.to_string())?;
    // The listed size can lie (an archive bomb): bounded by the preview limit.
    let result = fs::archive::extract_limited(arc, inner, &part, limit).and_then(|file| match std::fs::rename(&file, &out) {
        Ok(()) => Ok(out.clone()),
        Err(_) if out.is_file() => Ok(out.clone()),
        Err(e) => Err(e.to_string()),
    });
    let _ = std::fs::remove_dir_all(&part);
    result
}

/// Removes files other FolderFox runs unpacked for their previews: those
/// not used for a day (a running FolderFox touches `.alive` on every unpack).
fn sweep_previews(base: &Path, own: &Path) {
    let Ok(list) = std::fs::read_dir(base) else { return };
    for e in list.flatten() {
        let path = e.path();
        if path == own || !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let used = std::fs::metadata(path.join(".alive")).or_else(|_| e.metadata()).and_then(|m| m.modified());
        let age = used.ok().and_then(|t| t.elapsed().ok());
        if age.is_none_or(|a| a > Duration::from_secs(24 * 3600)) {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// Memory and frame budget for an animated GIF/WebP shown in the preview.
/// Animations above either limit fall back to their first frame.
pub const MAX_ANIM_BYTES: u64 = 64 << 20;
pub const MAX_ANIM_FRAMES: usize = 200;

/// Counts the frames in a GIF or animated WebP from its container without
/// decoding pixels. The reader is left at its starting position.
fn count_animation_frames<R: std::io::BufRead + std::io::Seek>(
    reader: &mut R,
    format: image::ImageFormat,
) -> Option<usize> {
    let start = reader.stream_position().ok()?;
    let count = match format {
        image::ImageFormat::Gif => count_gif_frames(reader),
        image::ImageFormat::WebP => count_webp_frames(reader),
        _ => None,
    };
    reader.seek(std::io::SeekFrom::Start(start)).ok()?;
    count
}

fn skip_gif_sub_blocks<R: std::io::Read>(r: &mut R) -> Option<()> {
    let mut n = [0u8; 1];
    loop {
        r.read_exact(&mut n).ok()?;
        if n[0] == 0 {
            return Some(());
        }
        let mut skip = [0u8; 255];
        r.read_exact(&mut skip[..usize::from(n[0])]).ok()?;
    }
}

fn count_gif_frames<R: std::io::Read>(r: &mut R) -> Option<usize> {
    let mut header = [0u8; 13];
    r.read_exact(&mut header).ok()?;
    if &header[..6] != b"GIF87a" && &header[..6] != b"GIF89a" {
        return None;
    }
    if header[10] & 0x80 != 0 {
        let len = 3usize * (1usize << (usize::from(header[10] & 7) + 1));
        let mut skip = vec![0u8; len];
        r.read_exact(&mut skip).ok()?;
    }
    let mut count = 0usize;
    loop {
        let mut marker = [0u8; 1];
        if r.read_exact(&mut marker).is_err() {
            break;
        }
        match marker[0] {
            0x3B => break,
            0x21 => {
                let mut label = [0u8; 1];
                r.read_exact(&mut label).ok()?;
                skip_gif_sub_blocks(r)?;
            }
            0x2C => {
                let mut desc = [0u8; 9];
                r.read_exact(&mut desc).ok()?;
                if desc[8] & 0x80 != 0 {
                    let len = 3usize * (1usize << (usize::from(desc[8] & 7) + 1));
                    let mut skip = vec![0u8; len];
                    r.read_exact(&mut skip).ok()?;
                }
                let mut lzw = [0u8; 1];
                r.read_exact(&mut lzw).ok()?;
                skip_gif_sub_blocks(r)?;
                count += 1;
            }
            _ => return None,
        }
    }
    Some(count)
}

fn count_webp_frames<R: std::io::Read + std::io::Seek>(r: &mut R) -> Option<usize> {
    use std::io::SeekFrom;
    let mut header = [0u8; 12];
    r.read_exact(&mut header).ok()?;
    if &header[..4] != b"RIFF" || &header[8..12] != b"WEBP" {
        return None;
    }
    let mut count = 0usize;
    loop {
        let mut chunk = [0u8; 8];
        if r.read_exact(&mut chunk).is_err() {
            break;
        }
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        if &chunk[..4] == b"ANMF" {
            count += 1;
        }
        let skip = i64::try_from(size + (size & 1)).ok()?;
        r.seek(SeekFrom::Current(skip)).ok()?;
    }
    Some(count)
}

fn animation_fits(frames: usize, (w, h): (u32, u32), max_bytes: u64, max_frames: usize) -> Option<()> {
    let frame_bytes = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
    if frame_bytes == 0 || frames > max_frames {
        return None;
    }
    (frame_bytes.checked_mul(frames as u64)? <= max_bytes).then_some(())
}

/// Decodes every frame of an animated GIF or WebP into BGRA frames with
/// delays, within `max_bytes` and `max_frames`. Returns `None` when the file is
/// not animated, damaged, or exceeds the budget, so the caller shows the first
/// frame instead.
pub fn decode_animation_with_limits<R: std::io::BufRead + std::io::Seek>(
    mut reader: R,
    format: image::ImageFormat,
    max_bytes: u64,
    max_frames: usize,
) -> Option<Vec<image::Frame>> {
    use image::{AnimationDecoder as _, ImageDecoder as _};

    let frame_count = count_animation_frames(&mut reader, format)?;
    if frame_count < 2 {
        return None;
    }

    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(max_bytes.max(1));

    let frames = match format {
        image::ImageFormat::Gif => {
            let mut decoder = image::codecs::gif::GifDecoder::new(reader).ok()?;
            decoder.set_limits(limits).ok()?;
            let (w, h) = decoder.dimensions();
            ensure_frame_fits(w, h, max_bytes)?;
            animation_fits(frame_count, (w, h), max_bytes, max_frames)?;
            collect_animation_frames(decoder.into_frames(), frame_count, (w, h), max_bytes, max_frames)?
        }
        image::ImageFormat::WebP => {
            let mut decoder = image::codecs::webp::WebPDecoder::new(reader).ok()?;
            if !decoder.has_animation() {
                return None;
            }
            decoder.set_limits(limits).ok()?;
            let _ = decoder.set_background_color(image::Rgba([0, 0, 0, 0]));
            let (w, h) = decoder.dimensions();
            ensure_frame_fits(w, h, max_bytes)?;
            animation_fits(frame_count, (w, h), max_bytes, max_frames)?;
            collect_animation_frames(decoder.into_frames(), frame_count, (w, h), max_bytes, max_frames)?
        }
        _ => return None,
    };

    (frames.len() >= 2).then_some(frames)
}

fn ensure_frame_fits(w: u32, h: u32, max_bytes: u64) -> Option<()> {
    let bytes = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
    (bytes > 0 && bytes <= max_bytes).then_some(())
}

fn collect_animation_frames(
    mut frames: impl Iterator<Item = image::ImageResult<image::Frame>>,
    frame_count: usize,
    (w, h): (u32, u32),
    max_bytes: u64,
    max_frames: usize,
) -> Option<Vec<image::Frame>> {
    let frame_bytes = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
    let mut out = Vec::with_capacity(frame_count.min(max_frames));
    let mut total = 0u64;
    for _ in 0..frame_count {
        // Check the header-derived frame size before decoding/allocating the
        // next frame so the peak does not exceed the byte budget.
        if out.len() >= max_frames || total.saturating_add(frame_bytes) > max_bytes {
            return None;
        }
        let mut frame = frames.next()?.ok()?;
        let bytes = frame.buffer().as_raw().len() as u64;
        if bytes == 0 || total.saturating_add(bytes) > max_bytes {
            return None;
        }
        total += bytes;
        // GPUI's RenderImage expects straight-alpha BGRA in an RgbaImage buffer.
        for pixel in frame.buffer_mut().chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        out.push(frame);
    }
    Some(out)
}

/// An animated GIF/WebP decoded with delays and the first frame's resolution.
fn decode_animated_image(path: &Path) -> Option<(Vec<image::Frame>, Info)> {
    let format = match path.extension()?.to_string_lossy().to_ascii_lowercase().as_str() {
        "gif" => image::ImageFormat::Gif,
        "webp" => image::ImageFormat::WebP,
        _ => return None,
    };
    let reader = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let frames = decode_animation_with_limits(reader, format, MAX_ANIM_BYTES, MAX_ANIM_FRAMES)?;
    let (w, h) = frames.first()?.buffer().dimensions();
    Some((frames, vec![(tr("Разрешение").into(), format!("{w} × {h}"))]))
}

/// The start of a text file, for known text extensions or any small file
/// without NUL bytes: (text, truncated).
pub fn read_text(path: &Path, ext: &str) -> Option<(String, bool)> {
    if ext.eq_ignore_ascii_case("epub") {
        return viewers::epub::preview_text(path).ok();
    }
    use std::io::Read as _;
    let mut file = viewers::regular::open(path).ok()?;
    let mut buf = vec![0u8; TEXT_LIMIT + 1];
    let mut len = 0;
    while len < buf.len() {
        match file.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(_) => return None,
        }
    }
    buf.truncate(len);
    let known = TEXT_EXTS.contains(&ext) || ext == "md" || ext == "markdown" || is_text_name(path);
    let sniff = &buf[..buf.len().min(8192)];
    let utf16_le = buf.starts_with(&[0xFF, 0xFE]);
    let utf16_be = buf.starts_with(&[0xFE, 0xFF]);
    let utf16 = utf16_le || utf16_be;
    let valid_utf8_prefix = match std::str::from_utf8(sniff) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    };
    if !known && !utf16 && (buf.is_empty() || sniff.contains(&0) || !valid_utf8_prefix) {
        return None;
    }
    let mut truncated = buf.len() > TEXT_LIMIT;
    buf.truncate(TEXT_LIMIT);
    let text = if utf16_le {
        let units: Vec<u16> = buf[2..].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else if utf16_be {
        let units: Vec<u16> = buf[2..].as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        let mut raw = buf.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&buf);
        if truncated && let Err(e) = std::str::from_utf8(raw)
            && e.error_len().is_none()
            && raw.len() - e.valid_up_to() <= 3
        {
            raw = &raw[..e.valid_up_to()];
        }
        String::from_utf8_lossy(raw).into_owned()
    };
    let mut text = text.replace("\r\n", "\n");
    if !matches!(ext, "tsv" | "csv") {
        text = text.replace('\t', "    ");
    }
    if let Some((cut, _)) = text.match_indices('\n').nth(TEXT_LINES) {
        text.truncate(cut);
        truncated = true;
    }
    Some((text, truncated))
}

/// Pixel size of a raster image from its header.
pub fn image_info(path: &Path) -> Info {
    image::ImageReader::open(path)
        .ok()
        .and_then(|r| r.with_guessed_format().ok())
        .and_then(|r| r.into_dimensions().ok())
        .map(|(w, h)| vec![(tr("Разрешение").to_string(), format!("{w} × {h}"))])
        .unwrap_or_default()
}

/// "1:02:03" or "2:03".
pub fn format_duration(secs: u64) -> String {
    viewers::util::format_duration(secs as f64)
}

/// Video duration, frame size, frame rate and bit rate: the shell property
/// system on Windows, `ffprobe` (if installed) elsewhere, with `mdls`/`afinfo`
/// fallback on macOS when `ffprobe` is missing.
pub fn media_info(path: &Path) -> Info {
    #[cfg(windows)]
    {
        imp::media_info(path)
    }
    #[cfg(not(windows))]
    {
        if let Some(ffprobe) = viewers::ffmpeg::find_tool("ffprobe") {
            let mut cmd = std::process::Command::new(ffprobe);
            cmd.args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
                .arg("stream=width,height,codec_name,r_frame_rate:format=duration,bit_rate")
                .args(["-of", "default=noprint_wrappers=1"])
                .arg(path);
            if let Some(out) = viewers::ffmpeg::run_captured(&mut cmd, Duration::from_secs(4), 64 * 1024) {
                let text = String::from_utf8_lossy(&out);
                let get = |k: &str| {
                    let prefix = format!("{k}=");
                    text.lines().find_map(|l| l.strip_prefix(&prefix)).map(str::to_string).filter(|v| v != "N/A")
                };
                let mut info = Vec::new();
                if let Some(d) = get("duration").and_then(|d| d.parse::<f64>().ok()) {
                    info.push((tr("Длительность").into(), format_duration(d as u64)));
                }
                if let (Some(w), Some(h)) = (get("width"), get("height")) {
                    info.push((tr("Кадр").into(), format!("{w} × {h}")));
                }
                if let Some(fps) = get("r_frame_rate").and_then(|r| {
                    let (a, b) = r.split_once('/')?;
                    let (a, b) = (a.parse::<f64>().ok()?, b.parse::<f64>().ok()?);
                    (b > 0.).then(|| a / b)
                }) {
                    info.push((tr("Частота кадров").into(), trf("{} к/с", &[&fs::decimal(fps, 2)])));
                }
                if let Some(c) = get("codec_name") {
                    info.push((tr("Кодек").into(), c));
                }
                if let Some(b) = get("bit_rate").and_then(|b| b.parse::<u64>().ok()) {
                    info.push((tr("Битрейт").into(), trf("{} кбит/с", &[&(b / 1000)])));
                }
                if !info.is_empty() {
                    return info;
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            return macos_media_info(path);
        }
        #[cfg(not(target_os = "macos"))]
        Vec::new()
    }
}

#[cfg(any(target_os = "macos", test))]
pub fn merge_missing_info(target: &mut Info, fallback: Info) {
    for (k, v) in fallback {
        if !target.iter().any(|(ek, _)| ek == &k) {
            target.push((k, v));
        }
    }
}

#[cfg(target_os = "macos")]
pub fn macos_afinfo_media_info(path: &Path) -> Info {
    let Ok(abs) = std::path::absolute(path) else { return Vec::new() };
    let mut cmd = std::process::Command::new("/usr/bin/afinfo");
    cmd.arg(&abs);
    if let Some(out) = viewers::ffmpeg::run_captured(&mut cmd, Duration::from_secs(3), 32 * 1024) {
        return parse_afinfo_media_info(&String::from_utf8_lossy(&out));
    }
    Vec::new()
}

#[cfg(target_os = "macos")]
fn macos_media_info(path: &Path) -> Info {
    let Ok(abs) = std::path::absolute(path) else { return Vec::new() };
    let mut info = Vec::new();
    let mut cmd = std::process::Command::new("/usr/bin/mdls");
    for key in [
        "kMDItemDurationSeconds",
        "kMDItemPixelWidth",
        "kMDItemPixelHeight",
        "kMDItemCodecs",
        "kMDItemTotalBitRate",
    ] {
        cmd.arg("-name").arg(key);
    }
    cmd.arg(&abs);
    if let Some(out) = viewers::ffmpeg::run_captured(&mut cmd, Duration::from_secs(3), 32 * 1024) {
        info = parse_mdls_media_info(&String::from_utf8_lossy(&out));
    }
    let missing_duration = !info.iter().any(|(k, _)| k == tr("Длительность"));
    let missing_bitrate = !info.iter().any(|(k, _)| k == tr("Битрейт"));
    if info.is_empty() || missing_duration || missing_bitrate {
        merge_missing_info(&mut info, macos_afinfo_media_info(&abs));
    }
    info
}

#[cfg(any(target_os = "macos", test))]
fn parse_mdls_string_list(after_eq: &str) -> Vec<String> {
    let trimmed = after_eq.trim_start();
    if trimmed.starts_with("(null)") || !trimmed.starts_with('(') {
        return Vec::new();
    }
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in trimmed[1..].chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                let val = cur.trim();
                if !val.is_empty() && val != "(null)" {
                    items.push(val.to_string());
                }
                cur.clear();
            }
            ')' if !in_quotes => {
                let val = cur.trim();
                if !val.is_empty() && val != "(null)" {
                    items.push(val.to_string());
                }
                break;
            }
            c => cur.push(c),
        }
    }
    items
}

#[cfg(any(target_os = "macos", test))]
pub fn parse_mdls_media_info(text: &str) -> Info {
    let get = |key: &str| {
        text.lines().find_map(|line| {
            let (k, v) = line.split_once('=')?;
            (k.trim() == key).then(|| v.trim())
        }).filter(|v| !v.is_empty() && *v != "(null)")
    };
    let mut info = Vec::new();
    if let Some(d) = get("kMDItemDurationSeconds").and_then(|v| v.parse::<f64>().ok())
        && d.is_finite()
        && d >= 0.
    {
        info.push((tr("Длительность").into(), format_duration(d as u64)));
    }
    if let (Some(w), Some(h)) = (
        get("kMDItemPixelWidth").and_then(|v| v.parse::<u64>().ok()),
        get("kMDItemPixelHeight").and_then(|v| v.parse::<u64>().ok()),
    ) {
        info.push((tr("Кадр").into(), format!("{w} × {h}")));
    }
    let mut offset = 0usize;
    if let Some(after_eq) = text.split_inclusive('\n').find_map(|line| {
        let start = offset;
        offset += line.len();
        let (k, _) = line.split_once('=')?;
        if k.trim() != "kMDItemCodecs" {
            return None;
        }
        let eq_pos = line.find('=')?;
        Some(&text[start + eq_pos + 1..])
    }) {
        let codecs = parse_mdls_string_list(after_eq);
        if !codecs.is_empty() {
            info.push((tr("Кодек").into(), codecs.join(", ")));
        }
    }
    if let Some(b) = get("kMDItemTotalBitRate").and_then(|v| v.parse::<f64>().ok())
        && b.is_finite()
        && b > 0.
        // Spotlight normally reports kbit/s, though some importers emit raw bps
        // (e.g. 320000 for 320 kbit/s). Skip ambiguous high values so afinfo can
        // supply an accurate bitrate instead of mis-scaling.
        && b < 200_000.
    {
        info.push((tr("Битрейт").into(), trf("{} кбит/с", &[&(b as u64)])));
    }
    info
}

#[cfg(any(target_os = "macos", test))]
pub fn parse_afinfo_media_info(text: &str) -> Info {
    let mut info = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("estimated duration:")
            && let Some(sec) = rest.split_whitespace().next().and_then(|v| v.parse::<f64>().ok())
            && sec.is_finite()
            && sec >= 0.
        {
            info.push((tr("Длительность").into(), format_duration(sec as u64)));
        } else if let Some(rest) = t.strip_prefix("bit rate:")
            && let Some(bps) = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok())
            && bps > 0
        {
            info.push((tr("Битрейт").into(), trf("{} кбит/с", &[&(bps / 1000)])));
        }
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    fn animated_gif_bytes() -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut out);
            encoder.set_repeat(image::codecs::gif::Repeat::Infinite).expect("repeat");
            for (i, delay_ms) in [120u32, 240].into_iter().enumerate() {
                let color = if i == 0 { [255, 0, 0, 255] } else { [0, 255, 0, 255] };
                let buffer = image::RgbaImage::from_pixel(2, 2, image::Rgba(color));
                let delay = image::Delay::from_numer_denom_ms(delay_ms, 1);
                encoder.encode_frame(image::Frame::from_parts(buffer, 0, 0, delay)).expect("frame");
            }
        }
        out
    }

    #[test]
    fn animated_gif_frames_keep_their_delays() {
        let gif = animated_gif_bytes();
        let frames = decode_animation_with_limits(
            std::io::Cursor::new(&gif),
            image::ImageFormat::Gif,
            MAX_ANIM_BYTES,
            MAX_ANIM_FRAMES,
        )
        .expect("two-frame animation");
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].buffer().dimensions(), (2, 2));
        assert_eq!(frames[0].delay().numer_denom_ms(), (120, 1));
        assert_eq!(frames[1].delay().numer_denom_ms(), (240, 1));
        // RGBA from the decoder is handed to GPUI as BGRA.
        let px = frames[0].buffer().as_raw();
        assert!(px[2] > 128 && px[0] < 128, "red must move to the blue channel: {px:?}");
    }

    #[test]
    fn animated_gif_over_the_budget_falls_back_to_the_first_frame() {
        let gif = animated_gif_bytes();
        let both = 2 * 2 * 4 * 2;
        assert!(
            decode_animation_with_limits(std::io::Cursor::new(&gif), image::ImageFormat::Gif, both, 200).is_some()
        );
        assert!(
            decode_animation_with_limits(std::io::Cursor::new(&gif), image::ImageFormat::Gif, both - 1, 200)
                .is_none()
        );
        assert!(
            decode_animation_with_limits(std::io::Cursor::new(&gif), image::ImageFormat::Gif, MAX_ANIM_BYTES, 1)
                .is_none()
        );
    }

    #[test]
    fn macos_mdls_and_afinfo_parsers_extract_media_metadata() {
        let mdls = r#"
kMDItemCodecs          = (
    "H.264",
    AAC
)
kMDItemDurationSeconds = 125.4
kMDItemPixelHeight     = 1080
kMDItemPixelWidth      = 1920
kMDItemTotalBitRate    = 4500
"#;
        let info = parse_mdls_media_info(mdls);
        assert!(info.iter().any(|(_, v)| v == "2:05"), "{info:?}");
        assert!(info.iter().any(|(_, v)| v == "1920 × 1080"), "{info:?}");
        assert!(info.iter().any(|(_, v)| v == "H.264, AAC"), "{info:?}");
        assert!(info.iter().any(|(_, v)| v == "4500 кбит/с"), "{info:?}");

        let empty = "kMDItemCodecs = (null)\nkMDItemDurationSeconds = (null)\nkMDItemPixelWidth = (null)\n";
        assert!(parse_mdls_media_info(empty).is_empty());

        let quoted_parens = r#"
kMDItemCodecs = (
    "MPEG-4 AAC (HE-AAC)",
    "H.264 (High Profile)"
)
kMDItemTotalBitRate = 320000
"#;
        let qp = parse_mdls_media_info(quoted_parens);
        assert!(qp.iter().any(|(k, v)| k == "Кодек" && v == "MPEG-4 AAC (HE-AAC), H.264 (High Profile)"), "{qp:?}");
        assert!(!qp.iter().any(|(k, _)| k == "Битрейт"), "ambiguous bps-scale bitrate must be skipped: {qp:?}");

        let afinfo = "estimated duration: 185.200 sec\nbit rate: 320000 bits per second\n";
        let audio = parse_afinfo_media_info(afinfo);
        assert!(audio.iter().any(|(_, v)| v == "3:05"), "{audio:?}");
        assert!(audio.iter().any(|(_, v)| v == "320 кбит/с"), "{audio:?}");

        let mut merged = vec![(tr("Длительность").into(), "9:99".into())];
        merge_missing_info(&mut merged, audio);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].1, "9:99");
        assert_eq!(merged[1].1, "320 кбит/с");
    }
}
