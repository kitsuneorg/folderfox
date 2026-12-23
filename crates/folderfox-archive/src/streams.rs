//! Streaming decompression and compression codecs for tar and single-file archives
//! (`plain`, `gz`, `zst`, `xz`, `bz2`).

use std::io;
use std::path::Path;

use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};

/// Compression algorithm wrapping a tar or single-file stream.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Comp {
    Plain,
    Gz,
    Zst,
    Xz,
    Bz2,
}

/// Decodes every concatenated Zstandard frame of a stream. `ruzstd`'s
/// `StreamingDecoder` stops after the first frame, dropping later frames of
/// multi-frame `.zst` archives.
struct MultiFrameZstd<R: io::BufRead> {
    source: R,
    decoder: FrameDecoder,
    active: bool,
}

impl<R: io::BufRead> MultiFrameZstd<R> {
    fn new(source: R) -> io::Result<Self> {
        let mut this = Self { source, decoder: FrameDecoder::new(), active: false };
        if !this.next_frame()? {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "empty zstd stream"));
        }
        this.active = true;
        Ok(this)
    }

    /// Initializes the next zstd frame, skipping skippable frames. Returns
    /// `false` when the stream ends cleanly at a frame boundary.
    fn next_frame(&mut self) -> io::Result<bool> {
        loop {
            if self.source.fill_buf()?.is_empty() {
                return Ok(false);
            }
            match self.decoder.init(&mut self.source) {
                Ok(()) => return Ok(true),
                Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                    length,
                    ..
                })) => {
                    let want = u64::from(length);
                    let mut limited = io::Read::take(&mut self.source, want);
                    let copied = io::copy(&mut limited, &mut io::sink())?;
                    if copied != want {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "truncated skippable zstd frame",
                        ));
                    }
                }
                Err(e) => return Err(io::Error::new(io::ErrorKind::InvalidData, e)),
            }
        }
    }
}

impl<R: io::BufRead> io::Read for MultiFrameZstd<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if !self.active {
                if !self.next_frame()? {
                    return Ok(0);
                }
                self.active = true;
            }
            if self.decoder.is_finished() && self.decoder.can_collect() == 0 {
                self.active = false;
                continue;
            }
            if self.decoder.can_collect() == 0 {
                self.decoder
                    .decode_blocks(&mut self.source, BlockDecodingStrategy::UptoBlocks(1))
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                continue;
            }
            match self.decoder.read(buf) {
                Ok(0) => {
                    if self.decoder.is_finished() {
                        self.active = false;
                        continue;
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "zstd decoder made no progress",
                    ));
                }
                Ok(n) => return Ok(n),
                Err(e) => return Err(e),
            }
        }
    }
}

/// Opens a bounded-memory streaming decoder over `arc`.
pub fn open_stream(arc: &Path, comp: Comp) -> Result<Box<dyn io::Read>, String> {
    let file = io::BufReader::new(std::fs::File::open(arc).map_err(|e| e.to_string())?);
    Ok(match comp {
        Comp::Plain => Box::new(file),
        Comp::Gz => Box::new(flate2::read::MultiGzDecoder::new(file)),
        Comp::Zst => Box::new(MultiFrameZstd::new(file).map_err(|e| e.to_string())?),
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
