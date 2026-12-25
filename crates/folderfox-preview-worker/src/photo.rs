//! Isolated modern photo decoding (`jxl`, `avif`, `heic`, `heif`, `jp2`,
//! `j2k`, `jpx`, `jpf`, `j2c`, `jpc`) inside `folderfox-preview-worker`.
//!
//! Decodes with bounded reads/pixels, applies EXIF/container orientation,
//! converts embedded ICC profiles to sRGB, downscales to fit `max_side`
//! (without upscaling), and converts RGBA8 to BGRA8 for the host.

use std::io::{Cursor, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use folderfox_preview_protocol::{ErrorCode, MAX_RASTER_DIM, checked_rgba_len};
use image::metadata::Orientation;
use image::{ColorType, DynamicImage, ImageDecoder, ImageError, ImageResult};

#[allow(dead_code)]
pub const EXTS: &[&str] = &["jxl", "avif", "heic", "heif", "jp2", "j2k", "jpx", "jpf", "j2c", "jpc"];

const MAX_PIXELS: u64 = 100_000_000;
const MAX_FILE: u64 = 512 << 20;
const MAX_AV1_BYTES: u64 = 600_000_020;
const AV1_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
/// How a JPEG XL file with boxes starts.
const JXL_BOX: &[u8] = b"\0\0\0\x0CJXL \r\n\x87\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoError {
    pub code: ErrorCode,
    pub message: String,
}

impl PhotoError {
    fn corrupt(message: impl Into<String>) -> Self {
        Self { code: ErrorCode::Corrupt, message: message.into() }
    }

    fn limit(message: impl Into<String>) -> Self {
        Self { code: ErrorCode::LimitExceeded, message: message.into() }
    }
}

impl std::fmt::Display for PhotoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PhotoError {}

fn damaged() -> String {
    "файл повреждён или не поддерживается".into()
}

fn broken(ext: &str, e: String) -> ImageError {
    ImageError::Decoding(image::error::DecodingError::new(
        image::error::ImageFormatHint::PathExtension(ext.into()),
        e,
    ))
}

fn classify_error(e: ImageError) -> PhotoError {
    match e {
        ImageError::Limits(_) => PhotoError::limit("Файл слишком большой для предпросмотра"),
        _ => PhotoError::corrupt(damaged()),
    }
}

fn slurp(r: &mut impl std::io::Read) -> ImageResult<Vec<u8>> {
    let mut out = Vec::new();
    r.take(MAX_FILE + 1).read_to_end(&mut out)?;
    if out.len() as u64 > MAX_FILE {
        return Err(broken("", "too large".into()));
    }
    Ok(out)
}

/// Read a bounded regular file without ever blocking on a FIFO/device.
fn read_limited(path: &Path, cap: u64) -> Result<Vec<u8>, PhotoError> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let f = opts.open(path).map_err(|e| PhotoError::corrupt(e.to_string()))?;
    let meta = f.metadata().map_err(|e| PhotoError::corrupt(e.to_string()))?;
    if !meta.is_file() {
        return Err(PhotoError::corrupt(damaged()));
    }
    if meta.len() > cap {
        return Err(PhotoError::limit("Файл слишком большой для предпросмотра"));
    }
    let mut out = Vec::with_capacity((meta.len() as usize).min(1 << 20));
    f.take(cap + 1).read_to_end(&mut out).map_err(|e| PhotoError::corrupt(e.to_string()))?;
    if out.len() as u64 > cap {
        return Err(PhotoError::limit("Файл слишком большой для предпросмотра"));
    }
    Ok(out)
}

/// Registers the modern codec hooks with `image` (cheap to call again).
fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        use image::hooks::{register_decoding_hook as read, register_format_detection_hook as detect};
        hayro_jpeg2000::integration::register_decoding_hook();
        for ext in ["j2k", "jpx", "jpf"] {
            read(ext.into(), Box::new(|r| Ok(Box::new(hayro_jpeg2000::integration::Jp2Decoder::new(r)?))));
        }
        read(
            "jxl".into(),
            Box::new(|r| Ok(Box::new(Upright(Box::new(jxl_oxide::integration::JxlDecoder::new(r)?))))),
        );
        detect("jxl".into(), &[0xFF, 0x0A], None);
        detect("jxl".into(), JXL_BOX, None);
        read("avif".into(), Box::new(|mut r| Ok(Box::new(Heif::avif(slurp(&mut r)?)?))));
        for ext in ["heic", "heif"] {
            read(
                ext.into(),
                Box::new(|mut r| {
                    let mut bytes = slurp(&mut r)?;
                    // "mif1" in front may be either of the two.
                    if !says_avif(&bytes) {
                        return Ok(Box::new(Heif::heic(bytes)?));
                    }
                    // The parser knows AVIF by the first brand only.
                    bytes[8..12].copy_from_slice(b"avif");
                    Ok(Box::new(Heif::avif(bytes)?))
                }),
            );
        }
        // The size of the first box is not part of the signature.
        const MASK: &[u8] = &[0, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255];
        detect("avif".into(), b"\0\0\0\0ftypavif", Some(MASK));
        detect("avif".into(), b"\0\0\0\0ftypavis", Some(MASK));
        for brand in [b"\0\0\0\0ftypheic", b"\0\0\0\0ftypheix", b"\0\0\0\0ftypmif1"] {
            detect("heic".into(), brand, Some(MASK));
        }
    });
}

/// Does the list of compatible brands name AVIF?
fn says_avif(file: &[u8]) -> bool {
    child(file, b"ftyp").is_some_and(|b| b.chunks_exact(4).enumerate().any(|(i, b)| i != 1 && b == b"avif"))
}

/// A reader that turned the picture itself: its EXIF still names the turn,
/// which must not be done twice.
struct Upright<'a>(Box<dyn ImageDecoder + 'a>);

impl ImageDecoder for Upright<'_> {
    fn dimensions(&self) -> (u32, u32) {
        self.0.dimensions()
    }
    fn color_type(&self) -> ColorType {
        self.0.color_type()
    }
    fn icc_profile(&mut self) -> ImageResult<Option<Vec<u8>>> {
        self.0.icc_profile()
    }
    fn exif_metadata(&mut self) -> ImageResult<Option<Vec<u8>>> {
        let exif = self.0.exif_metadata()?;
        // Some programs keep the mark JPEG puts before the TIFF header.
        Ok(exif.map(|e| e.strip_prefix(b"Exif\0\0").map(<[u8]>::to_vec).unwrap_or(e)))
    }
    fn orientation(&mut self) -> ImageResult<Orientation> {
        Ok(Orientation::NoTransforms)
    }
    fn set_limits(&mut self, mut limits: image::Limits) -> ImageResult<()> {
        let (w, h) = self.0.dimensions();
        limits.check_dimensions(w, h)?;
        if u64::from(w) * u64::from(h) > MAX_PIXELS {
            return Err(ImageError::Limits(image::error::LimitError::from_kind(
                image::error::LimitErrorKind::DimensionError,
            )));
        }
        // A photo of 12 megapixels takes about 400 MB on the way.
        let need = u64::from(w) * u64::from(h) * 48 + (64 << 20);
        limits.max_alloc = limits.max_alloc.map(|m| m.max(need));
        self.0.set_limits(limits)
    }
    fn read_image(self, buf: &mut [u8]) -> ImageResult<()> {
        self.0.read_image_boxed(buf)
    }
    fn read_image_boxed(self: Box<Self>, buf: &mut [u8]) -> ImageResult<()> {
        (*self).read_image(buf)
    }
}

/// A picture decoded as a whole.
struct Ready {
    img: DynamicImage,
    icc: Option<Vec<u8>>,
    exif: Option<Vec<u8>>,
}

/// A HEIF container: opening it costs nothing, the picture is decoded once
/// something of it is asked for.
struct Heif {
    ext: &'static str,
    bytes: Vec<u8>,
    size: (u32, u32),
    color: ColorType,
    read: fn(&[u8]) -> Result<Ready, String>,
    ready: Option<Ready>,
}

impl Heif {
    fn heic(bytes: Vec<u8>) -> ImageResult<Self> {
        let info = craft_heif::probe(&bytes).map_err(|e| broken("heic", e.to_string()))?;
        let color = if info.has_alpha { ColorType::Rgba8 } else { ColorType::Rgb8 };
        Ok(Heif { ext: "heic", bytes, size: (info.width, info.height), color, read: read_heic, ready: None })
    }

    fn avif(bytes: Vec<u8>) -> ImageResult<Self> {
        let bad = |e: avif_parse::Error| broken("avif", e.to_string());
        let file = avif_parse::read_avif(&mut &bytes[..]).map_err(bad)?;
        let meta = file.primary_item_metadata().map_err(bad)?;
        let (w, h) = (meta.max_frame_width.get(), meta.max_frame_height.get());
        let size = if turn(&bytes) % 2 == 1 { (h, w) } else { (w, h) };
        let color = match (meta.bit_depth > 8, file.alpha_item.is_some()) {
            (false, false) => ColorType::Rgb8,
            (false, true) => ColorType::Rgba8,
            (true, false) => ColorType::Rgb16,
            (true, true) => ColorType::Rgba16,
        };
        Ok(Heif { ext: "avif", bytes, size, color, read: read_avif, ready: None })
    }

    fn ready(&mut self) -> ImageResult<&Ready> {
        if self.ready.is_none() {
            let got = (self.read)(&self.bytes).map_err(|e| broken(self.ext, e))?;
            if ((got.img.width(), got.img.height()), got.img.color()) != (self.size, self.color) {
                return Err(broken(self.ext, damaged()));
            }
            self.ready = Some(got);
        }
        self.ready.as_ref().ok_or_else(|| broken(self.ext, damaged()))
    }
}

impl ImageDecoder for Heif {
    fn dimensions(&self) -> (u32, u32) {
        self.size
    }
    fn color_type(&self) -> ColorType {
        self.color
    }
    fn icc_profile(&mut self) -> ImageResult<Option<Vec<u8>>> {
        Ok(self.ready()?.icc.clone())
    }
    fn exif_metadata(&mut self) -> ImageResult<Option<Vec<u8>>> {
        Ok(self.ready()?.exif.clone())
    }
    fn orientation(&mut self) -> ImageResult<Orientation> {
        Ok(Orientation::NoTransforms)
    }
    fn read_image(mut self, buf: &mut [u8]) -> ImageResult<()> {
        buf.copy_from_slice(self.ready()?.img.as_bytes());
        Ok(())
    }
    fn read_image_boxed(self: Box<Self>, buf: &mut [u8]) -> ImageResult<()> {
        (*self).read_image(buf)
    }
}

/// Counterclockwise quarter turns the container asks for.
fn turn(file: &[u8]) -> u8 {
    property(file, b"irot").and_then(|p| p.first()).map_or(0, |a| a & 3)
}

fn read_heic(bytes: &[u8]) -> Result<Ready, String> {
    let opts = craft_heif::Options { max_pixels: MAX_PIXELS, ..Default::default() };
    let d = craft_heif::decode(bytes, &opts).map_err(|e| e.to_string())?;
    let px: Vec<u8> = d.data.iter().map(|v| (v >> 8) as u8).collect();
    let img = if d.has_alpha {
        image::RgbaImage::from_raw(d.width, d.height, px).map(DynamicImage::ImageRgba8)
    } else {
        image::RgbImage::from_raw(d.width, d.height, px).map(DynamicImage::ImageRgb8)
    };
    Ok(Ready { img: img.ok_or_else(damaged)?, icc: d.icc, exif: d.exif })
}

// ---------------------------------------------------------------------------
// AVIF
// ---------------------------------------------------------------------------

/// A decoded AV1 picture: planes of samples without padding.
struct Planes {
    w: usize,
    h: usize,
    bits: u32,
    /// Colour planes are halved in width, in height.
    half: (bool, bool),
    mono: bool,
    full_range: bool,
    matrix: u32,
    data: [Vec<u16>; 3],
}

/// Decodes the one picture in `obu` in a separate `--av1` worker process:
/// the decoder ends its process over damaged data.
fn decode_av1(obu: &[u8]) -> Result<Planes, String> {
    let out = av1_subprocess(obu)?;
    planes(&out).ok_or_else(damaged)
}

fn av1_worker_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let name = if cfg!(windows) { "folderfox-preview-worker.exe" } else { "folderfox-preview-worker" };
    if exe.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name)) {
        return Some(exe);
    }
    // Unit tests run from target/debug/deps; find the built worker binary.
    for anc in exe.ancestors().skip(1).take(6) {
        let p = anc.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn av1_subprocess(obu: &[u8]) -> Result<Vec<u8>, String> {
    if obu.is_empty() {
        return Err(damaged());
    }
    let exe = av1_worker_path().ok_or_else(|| "av1 decoder unavailable".to_string())?;
    let mut cmd = Command::new(exe);
    cmd.arg("--av1").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(damaged());
    };
    let child = Arc::new(Mutex::new(child));
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let killer_child = child.clone();
    let killer = std::thread::spawn(move || {
        if done_rx.recv_timeout(AV1_TIMEOUT).is_err()
            && let Ok(mut c) = killer_child.lock()
        {
            let _ = c.kill();
        }
    });
    let mut out = Vec::new();
    let wrote = stdin.write_all(obu);
    drop(stdin);
    if wrote.is_ok() {
        let mut limited = stdout.take(MAX_AV1_BYTES);
        let _ = limited.read_to_end(&mut out);
    }
    let _ = done_tx.send(());
    let _ = killer.join();
    if let Ok(mut c) = child.lock() {
        let _ = c.kill();
        let _ = c.wait();
    }
    if out.is_empty() { Err(damaged()) } else { Ok(out) }
}

/// Takes the answer of the `--av1` worker apart.
fn planes(out: &[u8]) -> Option<Planes> {
    let (head, mut rest) = out.split_at_checked(20)?;
    let n = |i: usize| u32::from_le_bytes([head[i * 4], head[i * 4 + 1], head[i * 4 + 2], head[i * 4 + 3]]);
    let (w, h, bits, flags) = (n(0), n(1), n(2), n(3));
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS || !matches!(bits, 8 | 10 | 12) {
        return None;
    }
    let (w, h) = (w as usize, h as usize);
    let (half, mono) = ((flags & 1 != 0, flags & 2 != 0), flags & 4 != 0);
    let mut data = [Vec::new(), Vec::new(), Vec::new()];
    for (i, plane) in data.iter_mut().enumerate().take(if mono { 1 } else { 3 }) {
        let count = if i == 0 { w * h } else { w.div_ceil(1 + half.0 as usize) * h.div_ceil(1 + half.1 as usize) };
        let (mine, more) = rest.split_at_checked(if bits == 8 { count } else { count * 2 })?;
        *plane = if bits == 8 {
            mine.iter().map(|v| u16::from(*v)).collect()
        } else {
            mine.chunks_exact(2).map(|v| u16::from_le_bytes([v[0], v[1]])).collect()
        };
        rest = more;
    }
    Some(Planes { w, h, bits, half, mono, full_range: flags & 8 != 0, matrix: n(4), data })
}

impl Planes {
    /// One pixel as RGB, 0..=1.
    fn rgb(&self, x: usize, y: usize) -> [f32; 3] {
        let max = ((1u32 << self.bits) - 1) as f32;
        let unit = (1u32 << (self.bits - 8)) as f32;
        let luma = |v: u16| if self.full_range { f32::from(v) / max } else { (f32::from(v) - 16. * unit) / (219. * unit) };
        let l = luma(self.data[0][y * self.w + x]);
        if self.mono {
            return [l; 3];
        }
        let cw = self.w.div_ceil(1 + self.half.0 as usize);
        let at = (y >> self.half.1 as usize) * cw + (x >> self.half.0 as usize);
        let (u, v) = (self.data[1][at], self.data[2][at]);
        if self.matrix == 0 {
            // Stored as green, blue, red.
            return [luma(v), l, luma(u)];
        }
        let mid = 128. * unit;
        let range = if self.full_range { max } else { 224. * unit };
        let (cb, cr) = ((f32::from(u) - mid) / range, (f32::from(v) - mid) / range);
        if self.matrix == 8 {
            return [l - cb + cr, l + cb, l - cb - cr];
        }
        let (kr, kb) = match self.matrix {
            1 => (0.2126, 0.0722),
            4 => (0.30, 0.11),
            7 => (0.212, 0.087),
            9 | 10 => (0.2627, 0.0593),
            _ => (0.299, 0.114),
        };
        let r = l + 2. * (1. - kr) * cr;
        let b = l + 2. * (1. - kb) * cb;
        [r, (l - kr * r - kb * b) / (1. - kr - kb), b]
    }
}

fn read_avif(bytes: &[u8]) -> Result<Ready, String> {
    let file = avif_parse::read_avif(&mut &bytes[..]).map_err(|e| e.to_string())?;
    let color = decode_av1(&file.primary_item)?;
    let alpha = file.alpha_item.as_ref().map(|a| decode_av1(a)).transpose()?;
    let (w, h) = (color.w, color.h);
    let alpha = alpha.filter(|a| (a.w, a.h) == (w, h));
    let pixel = |x: usize, y: usize| {
        let mut p = color.rgb(x, y);
        let a = alpha.as_ref().map(|a| a.rgb(x, y)[0].clamp(0., 1.));
        if let Some(a) = a.filter(|a| file.premultiplied_alpha && *a > 0.) {
            p = p.map(|c| c / a);
        }
        [p[0], p[1], p[2], a.unwrap_or(1.)]
    };
    // An alpha plane of another size is left out, its channel stays.
    let channels = if file.alpha_item.is_some() { 4 } else { 3 };
    let (wide, high) = (w as u32, h as u32);
    let places = (0..h).flat_map(|y| (0..w).map(move |x| (x, y)));
    let img = if color.bits > 8 {
        let mut px: Vec<u16> = Vec::with_capacity(w * h * channels);
        places.for_each(|(x, y)| px.extend(pixel(x, y)[..channels].iter().map(|c| (c.clamp(0., 1.) * 65535. + 0.5) as u16)));
        if channels == 4 {
            image::ImageBuffer::from_raw(wide, high, px).map(DynamicImage::ImageRgba16)
        } else {
            image::ImageBuffer::from_raw(wide, high, px).map(DynamicImage::ImageRgb16)
        }
    } else {
        let mut px: Vec<u8> = Vec::with_capacity(w * h * channels);
        places.for_each(|(x, y)| px.extend(pixel(x, y)[..channels].iter().map(|c| (c.clamp(0., 1.) * 255. + 0.5) as u8)));
        if channels == 4 {
            image::RgbaImage::from_raw(wide, high, px).map(DynamicImage::ImageRgba8)
        } else {
            image::RgbImage::from_raw(wide, high, px).map(DynamicImage::ImageRgb8)
        }
    };
    let mut img = img.ok_or_else(damaged)?;
    // Counterclockwise quarter turns, then the mirror.
    match turn(bytes) {
        1 => img = img.rotate270(),
        2 => img = img.rotate180(),
        3 => img = img.rotate90(),
        _ => {}
    }
    match property(bytes, b"imir").and_then(|p| p.first().map(|a| a & 1)) {
        Some(0) => img = img.flipv(),
        Some(_) => img = img.fliph(),
        None => {}
    }
    // Numbers (nclx) and a profile may both be there.
    let mut at = properties(bytes).unwrap_or_default();
    let mut icc = None;
    while let Some((kind, body, rest)) = next_box(at) {
        let profile = body.strip_prefix(b"prof").or(body.strip_prefix(b"rICC"));
        if &kind == b"colr" && icc.is_none() {
            icc = profile.map(<[u8]>::to_vec);
        }
        at = rest;
    }
    Ok(Ready { img, icc, exif: craft_heif::items::read(bytes).ok().and_then(|(exif, _)| exif) })
}

/// The property list of a HEIF container.
fn properties(file: &[u8]) -> Option<&[u8]> {
    let at = child(file, b"meta")?.get(4..)?;
    child(child(at, b"iprp")?, b"ipco")
}

/// The contents of the first property `kind`.
fn property<'a>(file: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    child(properties(file)?, kind)
}

/// The contents of the first box `kind` among the boxes in `data`.
fn child<'a>(mut data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    while let Some((k, body, rest)) = next_box(data) {
        if &k == kind {
            return Some(body);
        }
        data = rest;
    }
    None
}

/// The first box in `data`: its kind, its contents and what follows.
fn next_box(data: &[u8]) -> Option<([u8; 4], &[u8], &[u8])> {
    let kind = data.get(4..8)?.try_into().ok()?;
    let size = u32::from_be_bytes(data[..4].try_into().ok()?) as usize;
    let (head, size) = match size {
        0 => (8, data.len()),
        1 => (16, usize::try_from(u64::from_be_bytes(data.get(8..16)?.try_into().ok()?)).ok()?),
        n => (8, n),
    };
    Some((kind, data.get(head..size)?, &data[size..]))
}

/// The same colours with sRGB numbers, for pictures carrying an ICC profile.
fn to_srgb(img: DynamicImage, icc: &[u8]) -> DynamicImage {
    use moxcms::{ColorProfile, Layout, TransformOptions};
    let Ok(from) = ColorProfile::new_from_slice(icc) else { return img };
    let srgb = ColorProfile::new_srgb();
    let alpha = img.color().has_alpha();
    let layout = if alpha { Layout::Rgba } else { Layout::Rgb };
    let Ok(t) = from.create_transform_8bit(layout, &srgb, layout, TransformOptions::default()) else { return img };
    if alpha {
        let px = img.to_rgba8();
        let mut to = px.clone();
        if t.transform(&px, &mut to).is_ok() { DynamicImage::ImageRgba8(to) } else { img }
    } else {
        let px = img.to_rgb8();
        let mut to = px.clone();
        if t.transform(&px, &mut to).is_ok() { DynamicImage::ImageRgb8(to) } else { img }
    }
}

struct Decoded {
    img: DynamicImage,
    icc: Option<Vec<u8>>,
}

fn decode_bytes(bytes: Vec<u8>) -> Result<Decoded, PhotoError> {
    register();
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| PhotoError::corrupt(e.to_string()))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(classify_error)?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 {
        return Err(PhotoError::corrupt(damaged()));
    }
    if u64::from(w).saturating_mul(u64::from(h)) > MAX_PIXELS {
        return Err(PhotoError::limit("Файл слишком большой для предпросмотра"));
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let icc = decoder.icc_profile().ok().flatten();
    let mut img = DynamicImage::from_decoder(decoder).map_err(classify_error)?;
    if orientation != Orientation::NoTransforms {
        img.apply_orientation(orientation);
    }
    Ok(Decoded { img, icc })
}

/// Decodes `path` and returns `(width, height, bgra, info)`, fitting within
/// `max_side` (never upscaling).
pub fn decode(path: &Path, max_side: u32) -> Result<(u32, u32, Vec<u8>, Vec<(String, String)>), PhotoError> {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode_inner(path, max_side)));
    result.unwrap_or_else(|_| Err(PhotoError::corrupt(damaged())))
}

fn decode_inner(path: &Path, max_side: u32) -> Result<(u32, u32, Vec<u8>, Vec<(String, String)>), PhotoError> {
    let max_side = max_side.clamp(1, MAX_RASTER_DIM);
    let bytes = read_limited(path, MAX_FILE)?;
    let Decoded { mut img, icc } = decode_bytes(bytes)?;
    let (orig_w, orig_h) = (img.width(), img.height());
    if orig_w == 0 || orig_h == 0 {
        return Err(PhotoError::corrupt(damaged()));
    }
    if u64::from(orig_w).saturating_mul(u64::from(orig_h)) > MAX_PIXELS {
        return Err(PhotoError::limit("Файл слишком большой для предпросмотра"));
    }
    if orig_w > max_side || orig_h > max_side {
        img = img.thumbnail(max_side, max_side);
    }
    if let Some(icc) = icc.as_deref() {
        img = to_srgb(img, icc);
    }
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let expected = checked_rgba_len(w, h).map_err(|_| PhotoError::limit("Файл слишком большой для предпросмотра"))?;
    let mut px = rgba.into_raw();
    if px.len() != expected {
        return Err(PhotoError::corrupt(damaged()));
    }
    // RGBA8 -> BGRA8 (straight-alpha byte order expected by GPUI's RenderImage).
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    let info = vec![("Разрешение".to_string(), format!("{orig_w} × {orig_h}"))];
    Ok((w, h, px, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_modern_photos_return_clean_errors() {
        let dir = tempfile::tempdir().unwrap();
        let cases: [(&str, &[u8]); 7] = [
            ("bad.jxl", b"not a jxl"),
            ("truncated.jxl", &[0xFF, 0x0A, 0x00, 0x01]),
            ("bad.avif", b"\0\0\0\x1cftypavif\0\0\0\0avifmif1"),
            ("bad.heic", b"\0\0\0\x18ftypheic\0\0\0\0mif1heic"),
            ("bad.jp2", b"\0\0\0\x0CjP  \r\n\x87\n"),
            ("empty.jxl", b""),
            ("text.heif", b"not an image"),
        ];
        for (name, data) in cases {
            let p = dir.path().join(name);
            std::fs::write(&p, data).unwrap();
            let res = decode(&p, 256);
            assert!(res.is_err(), "{name} should fail cleanly");
            let err = res.unwrap_err();
            assert!(!err.message.is_empty(), "{name}");
        }
    }

    #[test]
    fn decodes_and_downscales_without_upscaling() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("pic.png");
        let mut img = image::RgbaImage::new(8, 4);
        for px in img.pixels_mut() {
            *px = image::Rgba([10, 20, 30, 255]);
        }
        img.save(&p).unwrap();

        let (w, h, px, info) = decode(&p, 512).unwrap();
        assert_eq!((w, h), (8, 4));
        assert_eq!(px.len(), 8 * 4 * 4);
        assert_eq!(&px[..4], &[30, 20, 10, 255]);
        assert!(info.iter().any(|(_, v)| v == "8 × 4"));

        let (w, h, px, info) = decode(&p, 4).unwrap();
        assert_eq!((w, h), (4, 2));
        assert_eq!(px.len(), 4 * 2 * 4);
        assert!(info.iter().any(|(_, v)| v == "8 × 4"));
    }

    #[test]
    fn missing_and_oversized_side_clamp() {
        let dir = tempfile::tempdir().unwrap();
        assert!(decode(&dir.path().join("missing.jxl"), 64).is_err());
        let p = dir.path().join("small.png");
        let img = image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 255]));
        img.save(&p).unwrap();
        let (w, h, _, _) = decode(&p, 0).unwrap();
        assert_eq!((w, h), (1, 1));
        let (w, h, _, _) = decode(&p, u32::MAX).unwrap();
        assert_eq!((w, h), (3, 2));
    }
}
