//! Streaming decompression and compression codecs for tar and single-file archives
//! (`plain`, `gz`, `zst`, `xz`, `bz2`).

use std::io;
use std::path::Path;

/// Compression algorithm wrapping a tar or single-file stream.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Comp {
    Plain,
    Gz,
    Zst,
    Xz,
    Bz2,
}

/// Opens a bounded-memory streaming decoder over `arc`.
pub fn open_stream(arc: &Path, comp: Comp) -> Result<Box<dyn io::Read>, String> {
    let file = io::BufReader::new(std::fs::File::open(arc).map_err(|e| e.to_string())?);
    Ok(match comp {
        Comp::Plain => Box::new(file),
        Comp::Gz => Box::new(flate2::read::MultiGzDecoder::new(file)),
        Comp::Zst => {
            Box::new(ruzstd::decoding::StreamingDecoder::new(file).map_err(|e| e.to_string())?)
        }
        // 512 MiB at most for the LZMA dictionary.
        Comp::Xz => Box::new(lzma_rust2::XzReader::new_mem_limit(file, true, 512 * 1024)),
        Comp::Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(file)),
    })
}

/// Reads the uncompressed size stored in an `.xz` footer, if available.
pub fn xz_uncompressed_size(file: std::fs::File) -> u64 {
    lzma_rust2::xz_uncompressed_size(io::BufReader::new(file)).unwrap_or(0)
}

/// Compresses `plain` into `tmp` using `comp` and `level` (`0` = store, `1..=9`).
/// Returns the temp file actually created (it may carry a suffix when `tmp`
/// was already taken).
pub fn compress_file(plain: &Path, tmp: &Path, comp: Comp, level: u32) -> Result<std::path::PathBuf, String> {
    let mut input = io::BufReader::new(std::fs::File::open(plain).map_err(|e| e.to_string())?);
    let (file, actual) = crate::create_new_unique(tmp).map_err(|e| e.to_string())?;
    let out = io::BufWriter::new(file);
    let built = (move || -> Result<(), String> {
        let mut out = match comp {
            Comp::Gz => {
                let mut enc = flate2::write::GzEncoder::new(out, flate2::Compression::new(level));
                io::copy(&mut input, &mut enc).map_err(|e| e.to_string())?;
                enc.finish().map_err(|e| e.to_string())?
            }
            Comp::Bz2 => {
                // bzip2 has no "stored" level: 1 is the lightest.
                let mut enc =
                    bzip2::write::BzEncoder::new(out, bzip2::Compression::new(level.max(1)));
                io::copy(&mut input, &mut enc).map_err(|e| e.to_string())?;
                enc.finish().map_err(|e| e.to_string())?
            }
            Comp::Xz => {
                let opts = lzma_rust2::XzOptions::with_preset(level);
                let mut enc = lzma_rust2::XzWriter::new(out, opts).map_err(|e| e.to_string())?;
                io::copy(&mut input, &mut enc).map_err(|e| e.to_string())?;
                enc.finish().map_err(|e| e.to_string())?
            }
            Comp::Zst => {
                let mut out = out;
                let zl = if level == 0 {
                    ruzstd::encoding::CompressionLevel::Uncompressed
                } else {
                    ruzstd::encoding::CompressionLevel::Fastest
                };
                ruzstd::encoding::compress(&mut input, &mut out, zl);
                out
            }
            Comp::Plain => out,
        };
        io::Write::flush(&mut out).map_err(|e| e.to_string())?;
        out.get_ref().sync_all().map_err(|e| e.to_string())
    })();
    match built {
        Ok(()) => Ok(actual),
        Err(e) => {
            let _ = std::fs::remove_file(&actual);
            Err(e)
        }
    }
}

/// Decompresses gzip bytes with an explicit output byte cap.
/// Returns `Err("LIMIT_EXCEEDED")` if uncompressed data exceeds `limit`.
pub fn gunzip_limited(data: &[u8], limit: u64) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(data)
        .take(limit.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() as u64 > limit {
        return Err("LIMIT_EXCEEDED".into());
    }
    Ok(out)
}

/// Compresses an in-memory buffer with `comp` and `level` (`0..=9`).
pub fn compress_bytes(mut data: &[u8], comp: Comp, level: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    match comp {
        Comp::Plain => out.extend_from_slice(data),
        Comp::Gz => {
            let mut enc = flate2::write::GzEncoder::new(&mut out, flate2::Compression::new(level));
            io::copy(&mut data, &mut enc).map_err(|e| e.to_string())?;
            enc.finish().map_err(|e| e.to_string())?;
        }
        Comp::Bz2 => {
            let mut enc =
                bzip2::write::BzEncoder::new(&mut out, bzip2::Compression::new(level.max(1)));
            io::copy(&mut data, &mut enc).map_err(|e| e.to_string())?;
            enc.finish().map_err(|e| e.to_string())?;
        }
        Comp::Xz => {
            let opts = lzma_rust2::XzOptions::with_preset(level);
            let mut enc = lzma_rust2::XzWriter::new(&mut out, opts).map_err(|e| e.to_string())?;
            io::copy(&mut data, &mut enc).map_err(|e| e.to_string())?;
            enc.finish().map_err(|e| e.to_string())?;
        }
        Comp::Zst => {
            let zl = if level == 0 {
                ruzstd::encoding::CompressionLevel::Uncompressed
            } else {
                ruzstd::encoding::CompressionLevel::Fastest
            };
            ruzstd::encoding::compress(&mut data, &mut out, zl);
        }
    }
    Ok(out)
}
