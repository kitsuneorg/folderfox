//! Virtual clipboard files (`FileGroupDescriptorW` + `FileContents` via `IStream`)
//! plus pasting clipboard text or bitmap (`CF_UNICODETEXT` / `CF_DIB`) as new files.
//!
//! Enables Ctrl+V from Outlook attachments, RDP sessions, Input Director, and
//! Windows Explorer zip views, as well as pasting screenshots directly into a folder.

use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IStream, STGMEDIUM, STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_DIB, CF_HDROP, CF_UNICODETEXT, OleGetClipboard, OleInitialize, OleUninitialize,
    ReleaseStgMedium,
};
use windows::core::w;

const DESCRIPTOR_SIZE: usize = 592;
const FD_ATTRIBUTES: u32 = 0x4;
const ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VirtualItem {
    pub name: String,
    pub is_dir: bool,
}

/// Parses a `FILEGROUPDESCRIPTORW` byte buffer into its item list.
pub fn parse_group(bytes: &[u8]) -> Vec<VirtualItem> {
    let Some(count) = bytes
        .get(..4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 0..count {
        let Some(d) = bytes.get(4 + i * DESCRIPTOR_SIZE..4 + (i + 1) * DESCRIPTOR_SIZE) else {
            break;
        };
        let at = |o: usize| u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
        let flags = at(0);
        let attrs = if flags & FD_ATTRIBUTES != 0 { at(36) } else { 0 };
        let words: Vec<u16> = d[72..]
            .as_chunks::<2>().0.iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .collect();
        out.push(VirtualItem {
            name: String::from_utf16_lossy(&words),
            is_dir: attrs & ATTRIBUTE_DIRECTORY != 0,
        });
    }
    out
}

/// Sanitizes a relative path coming from an untrusted clipboard source.
pub fn safe_rel(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in name.split(['\\', '/']) {
        if part.trim() == ".." {
            return None;
        }
        let clean: String = part
            .chars()
            .map(|c| if c < ' ' || "<>:\"|?*".contains(c) { '_' } else { c })
            .collect();
        let clean = clean.trim_end_matches([' ', '.']);
        if clean.is_empty() {
            continue;
        }
        out.push(clean);
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || meta.file_type().is_symlink()
}

/// Walks the components of `rel` below `base`, rejecting any existing
/// symlink, junction or other reparse point, and creating missing folders one
/// component at a time.
fn ensure_safe_dir(base: &Path, rel: &Path) -> Result<PathBuf, String> {
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(name) = comp else {
            return Err("bad path".into());
        };
        cur.push(name);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_reparse_point(&meta) {
                    return Err(format!("{}: {}", cur.display(), "bad path"));
                }
                if !meta.is_dir() {
                    return Err(format!("{}: {}", cur.display(), "bad path"));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match std::fs::create_dir(&cur) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let meta = std::fs::symlink_metadata(&cur).map_err(|e| e.to_string())?;
                    if is_reparse_point(&meta) || !meta.is_dir() {
                        return Err(format!("{}: {}", cur.display(), "bad path"));
                    }
                }
                Err(e) => return Err(e.to_string()),
            },
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(cur)
}

/// First free name for `wanted` (`name`, `name (2)`, ...), or `None` when all
/// candidates are taken. Uses `symlink_metadata` so a dangling link is never
/// mistaken for a free name.
fn free_path(wanted: &Path, is_dir: bool) -> Option<PathBuf> {
    if std::fs::symlink_metadata(wanted).is_err() {
        return Some(wanted.to_path_buf());
    }
    let parent = wanted.parent().unwrap_or(Path::new(""));
    let name = wanted.file_name().and_then(|n| n.to_str()).unwrap_or("item");
    for n in 2..10_000u32 {
        let candidate = parent.join(folderfox_core::transfer::numbered_name(name, is_dir, n));
        if std::fs::symlink_metadata(&candidate).is_err() {
            return Some(candidate);
        }
    }
    None
}

fn create_new_dir_unique(wanted: &Path) -> Result<PathBuf, String> {
    for _ in 0..128 {
        let Some(candidate) = free_path(wanted, true) else {
            return Err("File already exists".into());
        };
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("File already exists".into())
}

/// Opens a new file exclusively (`create_new`), retrying numbered names on
/// `AlreadyExists`; never follows or overwrites an existing entry.
fn create_exclusive_file(wanted: &Path, is_dir: bool) -> Result<(std::fs::File, PathBuf), String> {
    let parent = wanted.parent().ok_or_else(|| "no parent dir".to_string())?;
    let name = wanted
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "bad name".to_string())?;
    let candidates = std::iter::once(wanted.to_path_buf())
        .chain((2..10_000u32).map(|n| parent.join(folderfox_core::transfer::numbered_name(name, is_dir, n))));
    for candidate in candidates {
        match std::fs::symlink_metadata(&candidate) {
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => return Ok((file, candidate)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("File already exists".into())
}

fn write_new_file(wanted: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let (mut file, target) = create_exclusive_file(wanted, false)?;
    if let Err(e) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(&target);
        return Err(e.to_string());
    }
    Ok(target)
}

/// True when the clipboard holds virtual files (and NOT plain `CF_HDROP`).
pub fn has_virtual_files() -> bool {
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() {
            return false;
        }
        let fmt = RegisterClipboardFormatW(w!("FileGroupDescriptorW"));
        fmt != 0 && IsClipboardFormatAvailable(fmt).is_ok()
    }
}

/// Pastes virtual clipboard files into `dest_dir`. Never overwrites existing files.
/// Also gives an error per file that could not be written.
/// Blocking + OLE: call on a worker thread.
pub fn paste_virtual_files(dest_dir: &Path) -> Result<(Vec<PathBuf>, Vec<String>), String> {
    unsafe {
        let ole = OleInitialize(None).is_ok();
        let res = paste_virtual_inner(dest_dir);
        if ole {
            OleUninitialize();
        }
        res
    }
}

unsafe fn paste_virtual_inner(dest_dir: &Path) -> Result<(Vec<PathBuf>, Vec<String>), String> {
    let fmt_desc = unsafe { RegisterClipboardFormatW(w!("FileGroupDescriptorW")) };
    let fmt_contents = unsafe { RegisterClipboardFormatW(w!("FileContents")) };
    if fmt_desc == 0 || fmt_contents == 0 {
        return Err("Формат виртуальных файлов недоступен".into());
    }
    let dobj = unsafe { OleGetClipboard() }.map_err(|e| format!("OleGetClipboard: {e}"))?;
    let fe = FORMATETC {
        cfFormat: fmt_desc as u16,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let mut med: STGMEDIUM = unsafe { dobj.GetData(&fe) }.map_err(|e| format!("GetData: {e}"))?;
    let items = {
        let h = unsafe { med.u.hGlobal };
        let ptr = unsafe { GlobalLock(h) } as *const u8;
        let size = unsafe { GlobalSize(h) };
        let parsed = if !ptr.is_null() && size >= 4 {
            parse_group(unsafe { std::slice::from_raw_parts(ptr, size) })
        } else {
            Vec::new()
        };
        if !ptr.is_null() {
            let _ = unsafe { GlobalUnlock(h) };
        }
        parsed
    };
    unsafe { ReleaseStgMedium(&mut med) };

    let (mut created, mut failed) = (Vec::new(), Vec::new());
    for (idx, item) in items.iter().enumerate() {
        let Some(rel) = safe_rel(&item.name) else { continue };
        let Some(fname) = rel.file_name().and_then(|n| n.to_str()) else {
            failed.push(format!("{}: bad name", item.name));
            continue;
        };
        let parent_rel = rel.parent().unwrap_or(Path::new("")).to_path_buf();
        let parent = match ensure_safe_dir(dest_dir, &parent_rel) {
            Ok(p) => p,
            Err(e) => {
                failed.push(format!("{}: {e}", item.name));
                continue;
            }
        };
        let wanted = parent.join(fname);
        if item.is_dir {
            match create_new_dir_unique(&wanted) {
                Ok(target) => created.push(target),
                Err(e) => failed.push(format!("{}: {e}", item.name)),
            }
            continue;
        }
        let fe_c = FORMATETC {
            cfFormat: fmt_contents as u16,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: idx as i32,
            tymed: (TYMED_ISTREAM.0 | TYMED_HGLOBAL.0) as u32,
        };
        let mut cmed = match unsafe { dobj.GetData(&fe_c) } {
            Ok(m) => m,
            Err(e) => {
                failed.push(format!("{}: {e}", item.name));
                continue;
            }
        };
        let wrote = create_exclusive_file(&wanted, false).and_then(|(mut file, target)| {
            let res = write_medium(&cmed, &mut file);
            drop(file);
            match res {
                Ok(()) => Ok(target),
                Err(e) => {
                    let _ = std::fs::remove_file(&target);
                    Err(e)
                }
            }
        });
        unsafe { ReleaseStgMedium(&mut cmed) };
        match wrote {
            Ok(target) => created.push(target),
            Err(e) => failed.push(format!("{}: {e}", item.name)),
        }
    }
    Ok((created, failed))
}

fn write_medium(med: &STGMEDIUM, file: &mut std::fs::File) -> Result<(), String> {
    if med.tymed == TYMED_HGLOBAL.0 as u32 {
        let h: HGLOBAL = unsafe { med.u.hGlobal };
        let ptr = unsafe { GlobalLock(h) } as *const u8;
        let sz = unsafe { GlobalSize(h) };
        if ptr.is_null() {
            return Err("empty HGLOBAL".into());
        }
        let res = file
            .write_all(unsafe { std::slice::from_raw_parts(ptr, sz) })
            .map_err(|e| e.to_string());
        let _ = unsafe { GlobalUnlock(h) };
        return res;
    }
    if med.tymed == TYMED_ISTREAM.0 as u32 {
        let stream: Option<&IStream> = unsafe { med.u.pstm.as_ref() };
        let Some(stream) = stream else {
            return Err("null IStream".into());
        };
        let _ = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) };
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut got = 0u32;
            let hr = unsafe { stream.Read(buf.as_mut_ptr() as *mut _, buf.len() as u32, Some(&mut got)) };
            if hr.is_err() {
                return Err(format!("IStream::Read failed: {hr:?}"));
            }
            if got == 0 {
                break;
            }
            file.write_all(&buf[..got as usize]).map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    Err("unsupported TYMED".into())
}

/// Where the pixels start in a packed DIB of at least 40 bytes.
fn pixels_at(dib: &[u8]) -> usize {
    let at = |o: usize| u32::from_le_bytes([dib[o], dib[o + 1], dib[o + 2], dib[o + 3]]) as usize;
    let (header, bpp, compression, colors) = (at(0), u16::from_le_bytes([dib[14], dib[15]]), at(16), at(32));
    // Only the oldest header keeps the channel masks after itself
    // (BI_BITFIELDS, BI_ALPHABITFIELDS): most 32-bit screenshots.
    let masks = match (header, compression) {
        (40, 3) => 12,
        (40, 6) => 16,
        _ => 0,
    };
    let palette = match (colors, bpp) {
        (0, 1..=8) => 4 << bpp,
        (n, _) => n * 4,
    };
    header + masks + palette
}

/// Pastes a clipboard image (`CF_DIB` -> `.bmp`) or text (`CF_UNICODETEXT` -> `.txt`)
/// into `dest_dir` as a new file. Returns `Ok(Some(path))` if created, `Ok(None)` if neither format exists.
pub fn paste_text_or_image_as_file(dest_dir: &Path, image_name: &str, text_name: &str) -> Result<Option<PathBuf>, String> {
    unsafe {
        if OpenClipboard(None).is_err() {
            return Ok(None);
        }
        let result = (|| -> Result<Option<PathBuf>, String> {
            // Prefer bitmap (screenshots) over text.
            if IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok()
                && let Ok(h) = GetClipboardData(CF_DIB.0 as u32)
            {
                let hg = HGLOBAL(h.0);
                let ptr = GlobalLock(hg) as *const u8;
                let sz = GlobalSize(hg);
                if !ptr.is_null() && sz >= 40 {
                    let dib = std::slice::from_raw_parts(ptr, sz);
                    let offset = (14 + pixels_at(dib)) as u32;
                    let file_size = (14 + sz) as u32;
                    let mut bmp = Vec::with_capacity(14 + sz);
                    bmp.extend_from_slice(b"BM");
                    bmp.extend_from_slice(&file_size.to_le_bytes());
                    bmp.extend_from_slice(&[0u8; 4]);
                    bmp.extend_from_slice(&offset.to_le_bytes());
                    bmp.extend_from_slice(dib);
                    let _ = GlobalUnlock(hg);
                    let dst = write_new_file(&dest_dir.join(format!("{image_name}.bmp")), &bmp)?;
                    return Ok(Some(dst));
                }
                if !ptr.is_null() {
                    let _ = GlobalUnlock(hg);
                }
            }
            if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok()
                && let Ok(h) = GetClipboardData(CF_UNICODETEXT.0 as u32)
            {
                let hg = HGLOBAL(h.0);
                let ptr = GlobalLock(hg) as *const u16;
                let sz = GlobalSize(hg) / 2;
                if !ptr.is_null() && sz > 0 {
                    let slice = std::slice::from_raw_parts(ptr, sz);
                    let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                    let text = String::from_utf16_lossy(&slice[..len]);
                    let _ = GlobalUnlock(hg);
                    if !text.is_empty() {
                        let dst = write_new_file(&dest_dir.join(format!("{text_name}.txt")), text.as_bytes())?;
                        return Ok(Some(dst));
                    }
                } else if !ptr.is_null() {
                    let _ = GlobalUnlock(hg);
                }
            }
            Ok(None)
        })();
        let _ = CloseClipboard();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_start_after_masks_and_palette() {
        let dib = |header: u32, bpp: u16, compression: u32, colors: u32| {
            let mut d = vec![0u8; 40];
            d[0..4].copy_from_slice(&header.to_le_bytes());
            d[14..16].copy_from_slice(&bpp.to_le_bytes());
            d[16..20].copy_from_slice(&compression.to_le_bytes());
            d[32..36].copy_from_slice(&colors.to_le_bytes());
            pixels_at(&d)
        };
        assert_eq!(dib(40, 32, 0, 0), 40);
        assert_eq!(dib(40, 32, 3, 0), 52);
        assert_eq!(dib(124, 32, 3, 0), 124);
        assert_eq!(dib(40, 8, 0, 0), 40 + 1024);
        assert_eq!(dib(40, 8, 0, 16), 40 + 64);
    }
}
