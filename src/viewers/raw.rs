//! Camera RAW files: the largest embedded JPEG preview, with EXIF
//! orientation applied. No RAW demosaicing.

use crate::i18n::{tr, trf};
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;

use image::metadata::Orientation;

use super::{Bgra, Info, rgba_to_bgra};

pub const EXTS: &[&str] = &[
    "cr2", "cr3", "nef", "nrw", "arw", "srf", "sr2", "dng", "orf", "rw2", "raf", "pef", "srw", "x3f", "3fr", "erf", "kdc", "mrw",
];

/// How much of the file is read at most.
const MAX_READ: u64 = 96 << 20;
/// Smallest JPEG that counts as a preview.
const MIN_JPEG: usize = 1024;
const MAX_CANDIDATES: usize = 24;

#[derive(Default)]
struct Meta {
    make: String,
    model: String,
    orientation: Option<u8>,
    /// DateTimeOriginal, or the time the file was last written by the camera.
    taken: Option<String>,
    written: Option<String>,
    /// (offset, length) of JPEG candidates inside the TIFF data.
    jpegs: Vec<(usize, usize)>,
}

struct Tiff<'a> {
    d: &'a [u8],
    le: bool,
}

struct Entry {
    tag: u16,
    typ: u16,
    count: usize,
    /// Position of the value bytes (inline or out of line).
    at: usize,
}

fn type_size(t: u16) -> usize {
    match t {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 | 16 | 17 | 18 => 8,
        _ => 1,
    }
}

impl<'a> Tiff<'a> {
    fn new(d: &'a [u8]) -> Option<Self> {
        let le = match d.get(..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        Some(Tiff { d, le })
    }

    fn u16(&self, o: usize) -> Option<u16> {
        let b: [u8; 2] = self.d.get(o..o.checked_add(2)?)?.try_into().ok()?;
        Some(if self.le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    }

    fn u32(&self, o: usize) -> Option<u32> {
        let b: [u8; 4] = self.d.get(o..o.checked_add(4)?)?.try_into().ok()?;
        Some(if self.le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    }

    fn ifd(&self, off: usize) -> Option<(Vec<Entry>, usize)> {
        let n = usize::from(self.u16(off)?);
        let mut out = Vec::with_capacity(n.min(512));
        for i in 0..n.min(512) {
            let p = off.checked_add(2 + i * 12)?;
            let tag = self.u16(p)?;
            let typ = self.u16(p + 2)?;
            let count = usize::try_from(self.u32(p + 4)?).ok()?;
            let total = count.checked_mul(type_size(typ))?;
            let at = if total <= 4 { p + 8 } else { usize::try_from(self.u32(p + 8)?).ok()? };
            out.push(Entry { tag, typ, count, at });
        }
        let next = self.u32(off.checked_add(2 + n * 12)?).map_or(0, |v| v as usize);
        Some((out, next))
    }

    fn nums(&self, e: &Entry, max: usize) -> Vec<usize> {
        let sz = type_size(e.typ);
        (0..e.count.min(max))
            .filter_map(|i| {
                let p = e.at.checked_add(i * sz)?;
                match e.typ {
                    3 => self.u16(p).map(usize::from),
                    4 | 13 => self.u32(p).map(|v| v as usize),
                    1 | 7 => self.d.get(p).map(|&v| usize::from(v)),
                    _ => None,
                }
            })
            .collect()
    }

    fn string(&self, e: &Entry) -> String {
        let end = e.at.saturating_add(e.count.min(256));
        let Some(b) = self.d.get(e.at..end.min(self.d.len())) else { return String::new() };
        let b = b.split(|&c| c == 0).next().unwrap_or(&[]);
        String::from_utf8_lossy(b).trim().to_string()
    }

    fn walk(&self, first: usize, depth: usize, seen: &mut HashSet<usize>, m: &mut Meta, top: bool) {
        let mut off = first;
        let mut index = 0;
        while off != 0 && index < 8 && seen.insert(off) {
            let Some((entries, next)) = self.ifd(off) else { break };
            let (mut jif, mut jlen, mut comp, mut so, mut sl) = (None, None, None, None, None);
            for e in &entries {
                let first_num = || self.nums(e, 1).first().copied();
                match e.tag {
                    0x010F if top && index == 0 && m.make.is_empty() => m.make = self.string(e),
                    0x0110 if top && index == 0 && m.model.is_empty() => m.model = self.string(e),
                    0x0112 if top && index == 0 && m.orientation.is_none() => {
                        m.orientation = first_num().and_then(|v| u8::try_from(v).ok());
                    }
                    0x0132 if top && index == 0 => m.written = Some(self.string(e)),
                    0x9003 if m.taken.is_none() => m.taken = Some(self.string(e)),
                    // The EXIF block of its own.
                    0x8769 if depth < 3 => {
                        for sub in self.nums(e, 1) {
                            self.walk(sub, depth + 1, seen, m, false);
                        }
                    }
                    0x0103 => comp = first_num(),
                    0x0111 if e.count == 1 => so = first_num(),
                    0x0117 if e.count == 1 => sl = first_num(),
                    0x0201 => jif = first_num(),
                    0x0202 => jlen = first_num(),
                    // Panasonic JpgFromRaw.
                    0x002E if e.typ == 7 || e.typ == 1 => m.jpegs.push((e.at, e.count)),
                    0x014A if depth < 3 => {
                        for sub in self.nums(e, 8) {
                            self.walk(sub, depth + 1, seen, m, false);
                        }
                    }
                    _ => {}
                }
            }
            if let (Some(o), Some(l)) = (jif, jlen) {
                m.jpegs.push((o, l));
            }
            if let (Some(6 | 7), Some(o), Some(l)) = (comp, so, sl) {
                m.jpegs.push((o, l));
            }
            off = next;
            index += 1;
        }
    }
}

fn tiff_meta(d: &[u8]) -> Meta {
    let mut m = Meta::default();
    if let Some(t) = Tiff::new(d)
        && let Some(first) = t.u32(4) {
            let mut seen = HashSet::new();
            t.walk(first as usize, 0, &mut seen, &mut m, true);
        }
    m
}

/// Length of a JPEG stream starting at `d[0..]` (SOI), walking markers so that
/// embedded thumbnails inside APPn segments are skipped. `None` if malformed.
fn jpeg_len(d: &[u8]) -> Option<usize> {
    if d.get(..3)? != [0xFF, 0xD8, 0xFF] {
        return None;
    }
    let mut i = 2;
    loop {
        // Find marker.
        if *d.get(i)? != 0xFF {
            return None;
        }
        while *d.get(i + 1)? == 0xFF {
            i += 1;
        }
        let m = *d.get(i + 1)?;
        i += 2;
        match m {
            0xD9 => return Some(i),
            0x01 | 0xD0..=0xD8 => continue,
            0x00 => return None,
            _ => {}
        }
        let len = usize::from(u16::from_be_bytes([*d.get(i)?, *d.get(i + 1)?]));
        if len < 2 {
            return None;
        }
        i = i.checked_add(len)?;
        if m == 0xDA {
            // Entropy-coded data up to the next real marker.
            loop {
                let p = d.get(i..)?.iter().position(|&b| b == 0xFF)?;
                i += p;
                match d.get(i + 1)? {
                    0x00 | 0xD0..=0xD7 => i += 2,
                    _ => break,
                }
            }
        }
    }
}

/// EXIF TIFF block inside a JPEG's APP1 segment.
fn jpeg_exif(d: &[u8]) -> Option<&[u8]> {
    if d.len() < 2 || d[0] != 0xFF || d[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 2 <= d.len() {
        while i < d.len() && d[i] != 0xFF {
            i += 1;
        }
        while i < d.len() && d[i] == 0xFF {
            i += 1;
        }
        let m = *d.get(i)?;
        i += 1;
        if m == 0xDA || m == 0xD9 {
            break;
        }
        if matches!(m, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        let len = usize::from(u16::from_be_bytes([*d.get(i)?, *d.get(i + 1)?]));
        if len < 2 {
            return None;
        }
        if m == 0xE1 && d.get(i + 2..i + 8) == Some(b"Exif\0\0") {
            return d.get(i + 8..i.checked_add(len)?.min(d.len()));
        }
        i = i.checked_add(len)?;
    }
    None
}

/// How much of a photo is read for its EXIF block, which comes first.
const HEAD_READ: u64 = 256 << 10;

/// Width by height as shown, and when it was taken by the camera's clock.
/// Reads only the start of the file.
pub fn photo_facts(path: &Path) -> (Option<f32>, Option<chrono::NaiveDateTime>) {
    let mut head = Vec::new();
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.take(HEAD_READ).read_to_end(&mut head);
    }
    let modern = crate::photo_codecs::facts(&head);
    let mut meta = match &modern {
        Some((_, exif)) => exif.as_deref().map(tiff_meta).unwrap_or_default(),
        None => jpeg_exif(&head).map(tiff_meta).unwrap_or_else(|| tiff_meta(&head)),
    };
    if modern.is_some() {
        // The size told is the one after the turn.
        meta.orientation = None;
    }
    let taken = [meta.taken, meta.written].into_iter().flatten().find_map(|t| {
        let t = chrono::NaiveDateTime::parse_from_str(t.trim(), "%Y:%m:%d %H:%M:%S").ok()?;
        // A camera whose clock was never set.
        (chrono::Datelike::year(&t) > 1980).then_some(t)
    });
    let raw = path.extension().is_some_and(|e| EXTS.contains(&e.to_string_lossy().to_lowercase().as_str()));
    let size = modern.and_then(|(size, _)| size);
    let read = || {
        let reader = image::ImageReader::open(path).and_then(|r| r.with_guessed_format()).map_err(|e| e.to_string())?;
        reader.into_dimensions().map_err(|e| e.to_string())
    };
    // The first picture in a RAW file is often a small preview of another shape.
    let size = size.or_else(|| if raw { None } else { super::util::calm(read).ok() }).filter(|(w, h)| *w > 0 && *h > 0);
    let aspect = size.map(|(w, h)| {
        let a = w as f32 / h as f32;
        if matches!(meta.orientation, Some(5..=8)) { 1. / a } else { a }
    });
    (aspect, taken)
}

fn read_capped(path: &Path) -> Result<Vec<u8>, String> {
    let f = std::fs::File::open(path).map_err(|e| trf("Не удалось открыть файл: {}", &[&crate::i18n::say(&e)]))?;
    let mut buf = Vec::new();
    f.take(MAX_READ).read_to_end(&mut buf).map_err(|e| trf("Ошибка чтения: {}", &[&crate::i18n::say(&e)]))?;
    Ok(buf)
}

/// Scans for JPEG streams (bounded) and returns (offset, len) candidates.
fn scan_jpegs(d: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < d.len() && out.len() < MAX_CANDIDATES {
        let Some(p) = d[i..].windows(3).position(|w| w == [0xFF, 0xD8, 0xFF]) else { break };
        i += p;
        match jpeg_len(&d[i..]) {
            Some(l) if l >= MIN_JPEG => {
                out.push((i, l));
                i += l;
            }
            _ => i += 3,
        }
    }
    out
}

pub fn load(path: &Path) -> Result<(Bgra, Info), String> {
    picture(path).map(|(img, info)| (rgba_to_bgra(img.to_rgba8()), info))
}

/// The largest picture the camera put into the file, upright.
pub fn picture(path: &Path) -> Result<(image::DynamicImage, Info), String> {
    let data = read_capped(path)?;
    let mut meta = tiff_meta(&data);

    // Candidates from the IFD walk first, verified to start with a JPEG header.
    let mut cands: Vec<(usize, usize)> = meta
        .jpegs
        .iter()
        .filter_map(|&(o, l)| {
            let end = o.checked_add(l)?.min(data.len());
            let s = data.get(o..end)?;
            (s.len() >= MIN_JPEG && s.starts_with(&[0xFF, 0xD8])).then_some((o, s.len()))
        })
        .collect();
    if cands.is_empty() {
        cands = scan_jpegs(&data);
    }
    if cands.is_empty() {
        return Err(tr("В файле не найдено встроенного превью").into());
    }
    cands.sort_by_key(|&(_, l)| std::cmp::Reverse(l));
    cands.dedup();

    for (o, l) in cands.into_iter().take(MAX_CANDIDATES) {
        let bytes = &data[o..o + l];
        let Ok(mut img) = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg) else { continue };
        // Camera info from the preview's own EXIF when the container is not TIFF.
        if meta.make.is_empty() && meta.model.is_empty() {
            if let Some(m) = jpeg_exif(bytes).map(tiff_meta) {
                meta.make = m.make;
                meta.model = m.model;
                meta.orientation = meta.orientation.or(m.orientation);
            }
        } else if meta.orientation.is_none() {
            meta.orientation = jpeg_exif(bytes).and_then(|e| tiff_meta(e).orientation);
        }
        if let Some(or) = meta.orientation.and_then(Orientation::from_exif) {
            img.apply_orientation(or);
        }
        let mut info = Info::new();
        let cam = if meta.model.starts_with(&meta.make) || meta.make.is_empty() {
            meta.model
        } else {
            format!("{} {}", meta.make, meta.model)
        };
        if !cam.trim().is_empty() {
            info.push((tr("Камера").into(), cam.trim().to_string()));
        }
        info.push((tr("Размер превью").into(), format!("{} × {}", img.width(), img.height())));
        return Ok((img, info));
    }
    Err(tr("Встроенное превью не удалось декодировать").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = ImageBuffer::from_fn(w, h, |x, y| Rgb([(x * 7 % 256) as u8, (y * 5 % 256) as u8, 128u8]));
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        out.into_inner()
    }

    fn write_tmp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-raw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn entry(tag: u16, typ: u16, count: u32, val: u32) -> Vec<u8> {
        let mut e = Vec::new();
        e.extend(tag.to_le_bytes());
        e.extend(typ.to_le_bytes());
        e.extend(count.to_le_bytes());
        e.extend(val.to_le_bytes());
        e
    }

    #[test]
    fn date_and_shape_of_a_photo() {
        // A TIFF block: orientation 6 and a pointer to the EXIF block with the date.
        let date = b"2024:05:01 12:34:56\0";
        let mut t: Vec<u8> = b"II*\0".to_vec();
        t.extend(8u32.to_le_bytes());
        let entry = |tag: u16, typ: u16, n: u32, v: u32| {
            [tag.to_le_bytes().to_vec(), typ.to_le_bytes().to_vec(), n.to_le_bytes().to_vec(), v.to_le_bytes().to_vec()].concat()
        };
        t.extend(2u16.to_le_bytes());
        t.extend(entry(0x0112, 3, 1, 6));
        t.extend(entry(0x8769, 4, 1, 38));
        t.extend(0u32.to_le_bytes());
        assert_eq!(t.len(), 38);
        t.extend(1u16.to_le_bytes());
        t.extend(entry(0x9003, 2, 20, 56));
        t.extend(0u32.to_le_bytes());
        t.extend(date);
        let mut jpeg = Vec::new();
        image::DynamicImage::new_rgb8(40, 20)
            .write_to(&mut std::io::Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .unwrap();
        let mut app1 = vec![0xFF, 0xD8, 0xFF, 0xE1];
        app1.extend(((t.len() + 8) as u16).to_be_bytes());
        app1.extend(b"Exif\0\0");
        app1.extend(&t);
        app1.extend(&jpeg[2..]);
        let path = std::env::temp_dir().join(format!("folderfox-exif-{}.jpg", std::process::id()));
        std::fs::write(&path, app1).unwrap();
        let (aspect, taken) = photo_facts(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(aspect, Some(0.5));
        assert_eq!(taken.unwrap().to_string(), "2024-05-01 12:34:56");
        assert_eq!(photo_facts(Path::new("/nonexistent.jpg")), (None, None));
    }

    #[test]
    fn tiff_with_jpeg_and_orientation() {
        let j = jpeg(256, 128);
        // Layout: header(8) | IFD0 with 4 entries | camera strings | jpeg.
        let ifd_len = 2 + 4 * 12 + 4;
        let make_off = 8 + ifd_len;
        let make = b"TestCo\0\0";
        let jpeg_off = make_off + make.len();
        let mut f = b"II*\0".to_vec();
        f.extend(8u32.to_le_bytes());
        f.extend(4u16.to_le_bytes());
        f.extend(entry(0x010F, 2, make.len() as u32, make_off as u32));
        f.extend(entry(0x0112, 3, 1, 6)); // rotate 90 cw
        f.extend(entry(0x0201, 4, 1, jpeg_off as u32));
        f.extend(entry(0x0202, 4, 1, j.len() as u32));
        f.extend(0u32.to_le_bytes());
        f.extend(make);
        f.extend(&j);
        let p = write_tmp("a.nef", &f);
        let ((w, h, px), info) = load(&p).unwrap();
        assert_eq!((w, h), (128, 256)); // rotated
        assert_eq!(px.len(), (w * h * 4) as usize);
        assert!(info.iter().any(|(k, v)| k == "Камера" && v.contains("TestCo")));
    }

    #[test]
    fn scan_fallback_picks_largest() {
        let small = jpeg(40, 40);
        let big = jpeg(160, 120);
        let mut f = vec![0u8; 100];
        f.extend(&small);
        f.extend(vec![1u8; 50]);
        f.extend(&big);
        let p = write_tmp("b.cr3", &f);
        let ((w, h, _), _) = load(&p).unwrap();
        assert_eq!((w, h), (160, 120));
    }

    #[test]
    fn nothing_found() {
        let p = write_tmp("c.raf", &[0u8; 1000]);
        assert!(load(&p).is_err());
        let p = write_tmp("d.dng", b"II*\0\xff\xff\xff\xff");
        assert!(load(&p).is_err());
    }
}
