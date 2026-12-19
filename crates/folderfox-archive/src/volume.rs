//! Split archives (`name.7z.001`, `name.zip.001`, `name.001`, `x.part1.rar`,
//! `x.rar` + `x.r00`...): chains numbered volumes into one `Read + Seek` stream.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// If `name` ends with `.NNN` (3+ ASCII digits), returns `(base, number)`.
pub fn split_number(name: &str) -> Option<(&str, u32)> {
    let dot = name.rfind('.')?;
    let (base, rest) = name.split_at(dot);
    let digits = rest.strip_prefix('.')?;
    if base.is_empty() || digits.len() < 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((base, digits.parse().ok()?))
}

/// True for the first part of a numbered split set (`*.001`).
pub fn is_first_part(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(split_number)
        .is_some_and(|(_, n)| n == 1)
}

/// All existing numbered parts of a split archive in order.
pub fn volume_set(first: &Path) -> Vec<PathBuf> {
    let Some(name) = first.file_name().and_then(|n| n.to_str()) else {
        return vec![first.to_path_buf()];
    };
    let dir = first.parent().unwrap_or(Path::new(""));
    let Some((base, _)) = split_number(name) else {
        return vec![first.to_path_buf()];
    };
    let width = name.len() - base.len() - 1;
    let mut out = Vec::new();
    for i in 1..100_000u32 {
        let p = dir.join(format!("{base}.{i:0width$}"));
        if p.is_file() {
            out.push(p);
        } else {
            break;
        }
    }
    if out.is_empty() {
        out.push(first.to_path_buf());
    }
    out
}

/// `path` + ".001": the name of part `n` of a split archive.
pub fn part_path(path: &Path, n: u64) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{n:03}"));
    path.with_file_name(name)
}

/// Cuts the finished file `path` into `path.001`, `path.002`... of `size` bytes
/// (the last one may be smaller) and returns the first part. The file is taken
/// apart from its end, so this needs room for one more part, not for a second
/// copy. A file that fits one part stays as it is. On failure or cancel nothing
/// is left behind.
pub fn split_file(path: &Path, size: u64, obs: &dyn crate::Observer) -> Result<PathBuf, String> {
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size == 0 || len <= size {
        return Ok(path.to_path_buf());
    }
    let count = len.div_ceil(size);
    // The one after the last, too: it would be read as a part of this archive.
    if (1..=count + 1).any(|n| std::fs::symlink_metadata(part_path(path, n)).is_ok()) {
        let _ = std::fs::remove_file(path);
        return Err(format!("{}: already exists", part_path(path, 1).display()));
    }
    let cut = || -> io::Result<()> {
        let mut whole = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        for n in (2..=count).rev() {
            let from = (n - 1) * size;
            whole.seek(SeekFrom::Start(from))?;
            let mut part = std::fs::OpenOptions::new().write(true).create_new(true).open(part_path(path, n))?;
            // The bytes were reported while packing.
            let mut tail = crate::ObservedReader::new(&mut whole, obs, false);
            io::copy(&mut tail, &mut part)?;
            part.sync_all()?;
            whole.set_len(from)?;
        }
        drop(whole);
        std::fs::rename(path, part_path(path, 1))
    };
    cut().map_err(|e| {
        for n in 1..=count {
            let _ = std::fs::remove_file(part_path(path, n));
        }
        let _ = std::fs::remove_file(path);
        if obs.cancelled() { crate::CANCELLED.to_string() } else { e.to_string() }
    })?;
    Ok(part_path(path, 1))
}

/// Chains multiple files into a single seekable reader.
pub struct VolumeReader {
    parts: Vec<(File, u64)>,
    starts: Vec<u64>,
    total: u64,
    pos: u64,
}

impl VolumeReader {
    pub fn open(paths: &[PathBuf]) -> io::Result<Self> {
        let mut parts = Vec::with_capacity(paths.len());
        let mut starts = Vec::with_capacity(paths.len());
        let mut total = 0u64;
        for p in paths {
            let f = File::open(p)?;
            let len = f.metadata()?.len();
            starts.push(total);
            total += len;
            parts.push((f, len));
        }
        Ok(Self { parts, starts, total, pos: 0 })
    }
}

impl Read for VolumeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.total {
            return Ok(0);
        }
        let idx = self.starts.partition_point(|&s| s <= self.pos).saturating_sub(1);
        let (file, len) = &mut self.parts[idx];
        let off = self.pos - self.starts[idx];
        let want = buf.len().min((*len - off) as usize);
        if want == 0 {
            return Ok(0);
        }
        file.seek(SeekFrom::Start(off))?;
        let n = file.read(&mut buf[..want])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for VolumeReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let new = match from {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(d) => self.total as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek offset"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

/// Opens a plain file or the chained parts when `path` is a `.001` split set.
pub fn open_source(path: &Path) -> io::Result<Box<dyn ReadSeek>> {
    if is_first_part(path) {
        let set = volume_set(path);
        return Ok(Box::new(VolumeReader::open(&set)?));
    }
    Ok(Box::new(File::open(path)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_reader_chains_parts_seamlessly() {
        let dir = std::env::temp_dir().join(format!("folderfox-vol-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = dir.join("test.bin.001");
        let p2 = dir.join("test.bin.002");
        std::fs::write(&p1, b"hello ").unwrap();
        std::fs::write(&p2, b"world!").unwrap();

        let mut r = open_source(&p1).unwrap();
        let mut s = String::new();
        r.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello world!");
        r.seek(SeekFrom::Start(4)).unwrap();
        let mut tail = [0u8; 4];
        r.read_exact(&mut tail).unwrap();
        assert_eq!(&tail, b"o wo");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
