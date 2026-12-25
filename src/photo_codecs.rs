//! Picture formats the `image` crate has no reader or writer for: JPEG XL,
//! AVIF, JPEG 2000 and HEIC are read, AVIF, JPEG XL and lossy WebP written.
//! The readers are hooked into `image`, so everything that opens a picture
//! (viewer, thumbnails, conversion) gets them at once.

use std::io::Read as _;
use std::path::Path;

use image::metadata::Orientation;
use image::{ColorType, DynamicImage, ImageDecoder, ImageError, ImageResult};

use crate::i18n::tr;

/// Read here and not by every Windows.
pub const OWN_EXTS: &[&str] = &["jxl", "avif", "jp2", "j2k", "jpx", "jpf", "j2c", "jpc"];

/// How a JPEG XL file with boxes starts.
const JXL_BOX: &[u8] = b"\0\0\0\x0CJXL \r\n\x87\n";

const MAX_PIXELS: u64 = 100_000_000;
const MAX_FILE: u64 = 512 << 20;

/// Teaches `image` the formats; cheap to call again.
pub fn register() {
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

/// True when the leading bytes of a file are one of the modern photo formats
/// hooked into `image` by [`register`]: JPEG XL, JPEG 2000, AVIF or HEIC/HEIF.
pub(crate) fn is_modern_photo_magic(head: &[u8]) -> bool {
    // JPEG XL bare codestream / boxed container.
    if head.starts_with(&[0xFF, 0x0A]) || head.starts_with(JXL_BOX) {
        return true;
    }
    // JPEG 2000 JP2 container (the decoder checks only the 8-byte signature)
    // or raw J2K codestream.
    if head.starts_with(b"\x00\x00\x00\x0CjP  ") || head.starts_with(&[0xFF, 0x4F, 0xFF, 0x51]) {
        return true;
    }
    // ISO base media file format: an `ftyp` box whose major or compatible
    // brand names AVIF, HEIC/HEIF or JPEG XL.
    if head.len() < 12 || &head[4..8] != b"ftyp" {
        return false;
    }
    const BRANDS: [&[u8; 4]; 13] = [
        b"avif", b"avis", b"heic", b"heix", b"hevc", b"hevx", b"mif1", b"msf1", b"heim", b"heis", b"hevm", b"hevs",
        b"jxl ",
    ];
    let known = |brand: &[u8]| BRANDS.iter().any(|b| b.as_slice() == brand);
    if known(&head[8..12]) {
        return true;
    }
    let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let end = match size {
        0 | 1 => head.len(),
        n => n.min(head.len()),
    };
    head.get(16..end).is_some_and(|brands| brands.chunks_exact(4).any(known))
}

/// Sniffs the first bytes of `path` for a modern photo format regardless of
/// its extension. Blocking file I/O: call from background threads only, and
/// on Windows only after `folderfox_win::syncroots::is_placeholder_path`
/// skipped cloud placeholders so reading never recalls the file.
pub(crate) fn is_modern_photo_file(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 64];
    let mut len = 0;
    while len < head.len() {
        match file.read(&mut head[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    is_modern_photo_magic(&head[..len])
}

/// Does the list of compatible brands name AVIF?
fn says_avif(file: &[u8]) -> bool {
    child(file, b"ftyp").is_some_and(|b| b.chunks_exact(4).enumerate().any(|(i, b)| i != 1 && b == b"avif"))
}

fn broken(ext: &str, e: String) -> ImageError {
    ImageError::Decoding(image::error::DecodingError::new(image::error::ImageFormatHint::PathExtension(ext.into()), e))
}

fn damaged() -> String {
    tr("файл повреждён или не поддерживается").into()
}

fn slurp(r: &mut impl std::io::Read) -> ImageResult<Vec<u8>> {
    let mut out = Vec::new();
    r.take(MAX_FILE + 1).read_to_end(&mut out)?;
    if out.len() as u64 > MAX_FILE {
        return Err(broken("", "too large".into()));
    }
    Ok(out)
}

/// Waits until no other big picture is being decoded: a folder of them would
/// take gigabytes at once.
fn turn_for_big((w, h): (u32, u32)) -> Option<std::sync::MutexGuard<'static, ()>> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    (u64::from(w) * u64::from(h) > 24_000_000).then(|| ONE.lock().unwrap_or_else(|e| e.into_inner()))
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
            return Err(ImageError::Limits(image::error::LimitError::from_kind(image::error::LimitErrorKind::DimensionError)));
        }
        // A photo of 12 megapixels takes about 400 MB on the way.
        let need = u64::from(w) * u64::from(h) * 48 + (64 << 20);
        limits.max_alloc = limits.max_alloc.map(|m| m.max(need));
        self.0.set_limits(limits)
    }
    fn read_image(self, buf: &mut [u8]) -> ImageResult<()> {
        let _turn = turn_for_big(self.0.dimensions());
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
            let _turn = turn_for_big(self.size);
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

/// Size as shown and EXIF of a HEIC, AVIF or JPEG XL file, as far as its
/// first bytes tell; `None` for other files.
pub fn facts(head: &[u8]) -> Option<(Option<(u32, u32)>, Option<Vec<u8>>)> {
    if head.starts_with(JXL_BOX) {
        // Four bytes say how far behind them the TIFF header starts.
        let tiff = |e: &[u8]| {
            let skip = u32::from_be_bytes(e.get(..4)?.try_into().ok()?) as usize;
            Some(e.get(skip.checked_add(4)?..)?.to_vec())
        };
        return Some((None, child(head, b"Exif").and_then(tiff)));
    }
    if !craft_heif::items::is_heif(head) {
        return None;
    }
    // A photo made of tiles lists the size of a tile as well.
    let size = properties(head).and_then(|mut at| {
        let mut best = None;
        while let Some((kind, body, rest)) = next_box(at) {
            if &kind == b"ispe" && body.len() >= 12 {
                let n = |i: usize| u32::from_be_bytes([body[i], body[i + 1], body[i + 2], body[i + 3]]);
                best = best.max(Some((u64::from(n(4)) * u64::from(n(8)), n(4), n(8))));
            }
            at = rest;
        }
        best.map(|(_, w, h)| if turn(head) % 2 == 1 { (h, w) } else { (w, h) })
    });
    Some((size, craft_heif::items::read(head).ok().and_then(|(exif, _)| exif)))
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

/// Decodes the one picture in `obu`, in a process of its own: the decoder
/// ends its process over damaged data.
fn decode_av1(obu: &[u8]) -> Result<Planes, String> {
    let out = crate::preview_client::decode_av1(obu)?;
    planes(&out).ok_or_else(damaged)
}

/// Takes the answer of the worker apart.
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

// ---------------------------------------------------------------------------
// Writers
// ---------------------------------------------------------------------------

/// The same colours with sRGB numbers, for formats that cannot carry `icc`.
pub fn to_srgb(img: DynamicImage, icc: &[u8]) -> DynamicImage {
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

/// sRGB in, AVIF out; `quality` 1..=100.
pub fn write_avif(img: &DynamicImage, quality: u8, exif: Option<&[u8]>) -> Result<Vec<u8>, String> {
    use ravif::{Encoder, Img, RGB8, RGBA8};
    let mut enc = Encoder::new().with_quality(f32::from(quality)).with_alpha_quality(f32::from(quality).max(80.)).with_speed(7);
    if let Some(exif) = exif {
        // The place of the TIFF header comes first.
        enc = enc.with_exif([&[0; 4], exif].concat());
    }
    let (w, h) = (img.width() as usize, img.height() as usize);
    let done = if img.color().has_alpha() {
        let px: Vec<RGBA8> = img.to_rgba8().pixels().map(|p| RGBA8::new(p[0], p[1], p[2], p[3])).collect();
        enc.encode_rgba(Img::new(&px, w, h))
    } else {
        let px: Vec<RGB8> = img.to_rgb8().pixels().map(|p| RGB8::new(p[0], p[1], p[2])).collect();
        enc.encode_rgb(Img::new(&px, w, h))
    };
    done.map(|d| d.avif_file).map_err(|e| e.to_string())
}

/// sRGB in, JPEG XL without loss out.
pub fn write_jxl(img: &DynamicImage, exif: Option<&[u8]>) -> Result<Vec<u8>, String> {
    use zune_core::bit_depth::BitDepth;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::EncoderOptions;
    let (px, space) = match img {
        DynamicImage::ImageLuma8(i) => (i.as_raw().clone(), ColorSpace::Luma),
        _ if img.color().has_alpha() => (img.to_rgba8().into_raw(), ColorSpace::RGBA),
        _ => (img.to_rgb8().into_raw(), ColorSpace::RGB),
    };
    let options = EncoderOptions::new(img.width() as usize, img.height() as usize, space, BitDepth::Eight);
    let mut out = Vec::new();
    zune_jpegxl::JxlSimpleEncoder::new(&px, options).encode(&mut out).map_err(|e| format!("{e:?}"))?;
    Ok(jxl_with_exif(out, exif))
}

/// Puts a bare JPEG XL stream into a container that has room for EXIF.
pub fn jxl_with_exif(jxl: Vec<u8>, exif: Option<&[u8]>) -> Vec<u8> {
    let Some(exif) = exif else { return jxl };
    let exif = [&[0; 4], exif].concat();
    let put = |out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]| {
        out.extend((body.len() as u32 + 8).to_be_bytes());
        out.extend(kind);
        out.extend(body);
    };
    if !jxl.starts_with(&[0xFF, 0x0A]) {
        let mut out = jxl;
        put(&mut out, b"Exif", &exif);
        return out;
    }
    let mut out = b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ".to_vec();
    put(&mut out, b"Exif", &exif);
    put(&mut out, b"jxlc", &jxl);
    out
}

/// Lossy WebP; `quality` 1..=100.
pub fn write_webp(img: &DynamicImage, quality: u8, icc: Option<&[u8]>, exif: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let (w, h) = (img.width(), img.height());
    if w > 16_383 || h > 16_383 {
        return Err(tr("WebP не бывает больше 16383 точек по стороне").into());
    }
    let alpha = img.color().has_alpha();
    let mut out = std::ptr::null_mut();
    // SAFETY: the buffer holds `h` rows of `w` pixels; the result is copied
    // and given back to libwebp.
    let file = unsafe {
        let len = if alpha {
            let px = img.to_rgba8();
            libwebp_sys::WebPEncodeRGBA(px.as_ptr(), w as i32, h as i32, w as i32 * 4, f32::from(quality), &mut out)
        } else {
            let px = img.to_rgb8();
            libwebp_sys::WebPEncodeRGB(px.as_ptr(), w as i32, h as i32, w as i32 * 3, f32::from(quality), &mut out)
        };
        if len == 0 || out.is_null() {
            return Err(tr("libwebp не записал файл").into());
        }
        let file = std::slice::from_raw_parts(out, len).to_vec();
        libwebp_sys::WebPFree(out.cast());
        file
    };
    if icc.is_none() && exif.is_none() {
        return Ok(file);
    }
    let put = |out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]| {
        out.extend(kind);
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
    };
    let mut chunks = &file[12..];
    if chunks.starts_with(b"VP8X") {
        chunks = &chunks[18..];
    }
    let mut body = b"WEBP".to_vec();
    let flags = u32::from(icc.is_some()) << 5 | u32::from(alpha) << 4 | u32::from(exif.is_some()) << 3;
    let mut head = flags.to_le_bytes().to_vec();
    head.extend(&(w - 1).to_le_bytes()[..3]);
    head.extend(&(h - 1).to_le_bytes()[..3]);
    put(&mut body, b"VP8X", &head);
    if let Some(icc) = icc {
        put(&mut body, b"ICCP", icc);
    }
    body.extend(chunks);
    if let Some(exif) = exif {
        put(&mut body, b"EXIF", exif);
    }
    let mut out = Vec::new();
    put(&mut out, b"RIFF", &body);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An ISO BMFF file-type box with `major`, a zero minor version and
    /// `brands` as compatible brands.
    fn ftyp(major: &[u8; 4], brands: &[&[u8; 4]]) -> Vec<u8> {
        let size = 16 + brands.len() * 4;
        let mut out = Vec::new();
        out.extend((size as u32).to_be_bytes());
        out.extend(b"ftyp");
        out.extend(major);
        out.extend([0u8; 4]);
        for b in brands {
            out.extend(*b);
        }
        out
    }

    #[test]
    fn modern_photo_magic_detects_all_hooked_formats() {
        assert!(is_modern_photo_magic(&[0xFF, 0x0A, 0, 1]));
        assert!(is_modern_photo_magic(JXL_BOX));
        assert!(is_modern_photo_magic(b"\x00\x00\x00\x0CjP  \r\n\x87\n\0\0"));
        // The JPEG 2000 decoder recognizes the short 8-byte JP2 signature,
        // even when the bytes after it are truncated or mutated.
        assert!(is_modern_photo_magic(b"\x00\x00\x00\x0CjP  XXXX"));
        assert!(is_modern_photo_magic(&[0xFF, 0x4F, 0xFF, 0x51, 0, 0]));
        for major in [b"avif", b"avis", b"heic", b"heix", b"hevc", b"hevx", b"mif1", b"msf1", b"heim", b"heis", b"hevm", b"hevs", b"jxl "] {
            assert!(is_modern_photo_magic(&ftyp(major, &[])), "major {:?}", String::from_utf8_lossy(major));
        }
        // Compatible brand only: e.g. major "mif1" with "avif" behind it.
        assert!(is_modern_photo_magic(&ftyp(b"isom", &[b"avif"])));
        assert!(is_modern_photo_magic(&ftyp(b"xxxx", &[b"iso2", b"heic"])));
    }

    #[test]
    fn modern_photo_magic_ignores_ordinary_images() {
        assert!(!is_modern_photo_magic(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"));
        assert!(!is_modern_photo_magic(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F']));
        assert!(!is_modern_photo_magic(b"GIF89a\x01\x00\x01\x00"));
        assert!(!is_modern_photo_magic(b"RIFF\x24\x00\x00\x00WEBPVP8 "));
        // Too short, unrelated ftyp brands, or brands past the box size.
        assert!(!is_modern_photo_magic(b"\x00\x00\x00\x0CjP "));
        assert!(!is_modern_photo_magic(&ftyp(b"isom", &[b"iso2", b"mp41"])));
        let mut past_size = ftyp(b"isom", &[]);
        past_size.extend(b"avif");
        assert!(!is_modern_photo_magic(&past_size));
    }

    #[test]
    fn modern_photo_file_sniffs_renamed_files_and_rejects_ordinary_ones() {
        let dir = tempfile::tempdir().unwrap();
        let modern: [(&str, Vec<u8>); 7] = [
            ("renamed-jxl.png", vec![0xFF, 0x0A, 0, 1, 2, 3]),
            ("renamed-jxl-box.jpg", JXL_BOX.to_vec()),
            ("renamed-jp2.png", b"\x00\x00\x00\x0CjP  \r\n\x87\n".to_vec()),
            ("renamed-j2k.png", vec![0xFF, 0x4F, 0xFF, 0x51, 0, 0]),
            ("renamed-avif.png", ftyp(b"avif", &[])),
            ("renamed-heic.jpg", ftyp(b"heic", &[])),
            ("renamed-mif1.png", ftyp(b"mif1", &[])),
        ];
        for (name, bytes) in modern {
            let path = dir.path().join(name);
            std::fs::write(&path, &bytes).unwrap();
            assert!(is_modern_photo_file(&path), "{name} must route to the worker");
        }
        let ordinary: [(&str, &[u8]); 4] = [
            ("real.png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"),
            ("real.jpg", &[0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F']),
            ("real.gif", b"GIF89a\x01\x00\x01\x00"),
            ("real.webp", b"RIFF\x24\x00\x00\x00WEBPVP8 "),
        ];
        for (name, bytes) in ordinary {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            assert!(!is_modern_photo_file(&path), "{name} must stay in the normal path");
        }
        // Missing files report false instead of panicking.
        assert!(!is_modern_photo_file(&dir.path().join("missing.png")));
    }
}
