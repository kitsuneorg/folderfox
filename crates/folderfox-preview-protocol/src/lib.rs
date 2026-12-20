//! Versioned IPC protocol between FolderFox UI (Lens / DirectLook) and
//! `folderfox-preview-worker` (`FEN-011`).
//!
//! Wire framing (little-endian):
//! `[u32 header_len][UTF-8 JSON header][u32 payload_len][raw binary payload]`
//!
//! All lengths and raster dimensions are validated with checked arithmetic
//! *before* allocation.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const PROTOCOL_MAJOR: u32 = 1;
pub const PROTOCOL_MINOR: u32 = 1;

/// Maximum JSON header size (1 MiB, accommodates code syntax span responses).
pub const MAX_HEADER_BYTES: usize = 1024 * 1024;
/// Largest PDF text response. Kept well below `MAX_HEADER_BYTES` so the
/// JSON-escaped text (up to 2x its raw UTF-8 length) always fits.
pub const MAX_PDF_TEXT_BYTES: usize = 256 * 1024;
/// Maximum binary payload size in a single IPC frame (128 MiB, covers BGRA frames and STEP meshes).
pub const MAX_PAYLOAD_BYTES: usize = 128 * 1024 * 1024;
/// Maximum single raster dimension allowed over IPC.
pub const MAX_RASTER_DIM: u32 = 8192;
/// Maximum total pixel count (`width * height`) allowed per raster response.
pub const MAX_RASTER_PIXELS: u64 = 16 * 1024 * 1024;

/// Lossless native OS path encoding (never uses lossy UTF-8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NativePath {
    WindowsUtf16(Vec<u16>),
    UnixBytes(Vec<u8>),
    Utf8(String),
}

impl NativePath {
    pub fn from_path(path: &Path) -> Self {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt as _;
            Self::WindowsUtf16(path.as_os_str().encode_wide().collect())
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            Self::UnixBytes(path.as_os_str().as_bytes().to_vec())
        }
        #[cfg(not(any(windows, unix)))]
        {
            Self::Utf8(path.to_string_lossy().into_owned())
        }
    }

    pub fn to_path_buf(&self) -> Result<PathBuf, String> {
        match self {
            #[cfg(windows)]
            Self::WindowsUtf16(units) => {
                use std::os::windows::ffi::OsStringExt as _;
                if units.contains(&0) {
                    return Err("path contains interior NUL".into());
                }
                Ok(PathBuf::from(std::ffi::OsString::from_wide(units)))
            }
            #[cfg(unix)]
            Self::UnixBytes(bytes) => {
                use std::os::unix::ffi::OsStringExt as _;
                if bytes.contains(&0) {
                    return Err("path contains interior NUL".into());
                }
                Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes.clone())))
            }
            Self::Utf8(s) => {
                if s.contains('\0') {
                    return Err("path contains interior NUL".into());
                }
                Ok(PathBuf::from(s))
            }
            #[allow(unreachable_patterns)]
            _ => Err("path encoding does not match host OS".into()),
        }
    }
}

/// Computes `width * height * 4` using checked arithmetic and enforces protocol caps.
pub fn checked_rgba_len(width: u32, height: u32) -> Result<usize, String> {
    if width == 0 || height == 0 || width > MAX_RASTER_DIM || height > MAX_RASTER_DIM {
        return Err(format!("raster dimensions {width}x{height} out of bounds"));
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| "pixel count overflow".to_string())?;
    if pixels > MAX_RASTER_PIXELS {
        return Err(format!("pixel count {pixels} exceeds cap {MAX_RASTER_PIXELS}"));
    }
    let bytes = pixels
        .checked_mul(4)
        .ok_or_else(|| "rgba byte length overflow".to_string())?;
    let bytes = usize::try_from(bytes).map_err(|_| "rgba byte length exceeds usize".to_string())?;
    if bytes > MAX_PAYLOAD_BYTES {
        return Err(format!("rgba payload {bytes} exceeds cap {MAX_PAYLOAD_BYTES}"));
    }
    Ok(bytes)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    IncompatibleProtocol,
    InvalidRequest,
    NotFound,
    Unsupported,
    Corrupt,
    LimitExceeded,
    Cancelled,
    Internal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Request {
    Hello {
        major: u32,
        minor: u32,
        build_id: String,
    },
    RenderRaster {
        request_id: u64,
        generation: u64,
        path: NativePath,
        max_width: u32,
        max_height: u32,
    },
    RenderPdfPage {
        request_id: u64,
        generation: u64,
        path: NativePath,
        page_index: u32,
        max_side: u32,
    },
    PdfInfo {
        request_id: u64,
        generation: u64,
        path: NativePath,
    },
    PdfRenderRegion {
        request_id: u64,
        generation: u64,
        path: NativePath,
        page_index: u32,
        region: [f32; 4],
        out_w: u32,
        out_h: u32,
    },
    PdfClearCache,
    PdfText {
        path: NativePath,
        max_bytes: usize,
    },
    DocOpen {
        request_id: u64,
        generation: u64,
        path: NativePath,
    },
    DocRenderPage {
        request_id: u64,
        generation: u64,
        path: NativePath,
        page_index: u32,
        side: u32,
    },
    DocClearCache,
    FigmaRender {
        request_id: u64,
        generation: u64,
        path: NativePath,
        side: u32,
    },
    PsdLoad {
        request_id: u64,
        generation: u64,
        path: NativePath,
    },
    StepTessellate {
        request_id: u64,
        generation: u64,
        path: NativePath,
    },
    CodeHighlight {
        request_id: u64,
        generation: u64,
        text: String,
        name: String,
        ext: String,
        dark: bool,
    },
    InspectModel3d {
        request_id: u64,
        generation: u64,
        path: NativePath,
    },
    Cancel {
        request_id: u64,
    },
    Shutdown,
}

/// Compact syntax highlight span: `(start, end, [r, g, b], bold, italic)`.
pub type CodeSpan = (usize, usize, [u8; 3], bool, bool);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Response {
    HelloAck {
        major: u32,
        minor: u32,
        build_id: String,
        capabilities: Vec<String>,
    },
    OkAck,
    /// Binary frame payload holds tightly packed RGBA8 (`width * height * 4` bytes).
    RasterReady {
        request_id: u64,
        generation: u64,
        width: u32,
        height: u32,
        source_width: u32,
        source_height: u32,
    },
    /// Binary frame payload holds tightly packed RGBA8 (`width * height * 4` bytes).
    PdfPageReady {
        request_id: u64,
        generation: u64,
        page_index: u32,
        page_count: u32,
        width: u32,
        height: u32,
    },
    PdfText {
        text: String,
    },
    /// Binary frame payload holds tightly packed BGRA8 (`width * height * 4` bytes).
    BgraReady {
        request_id: u64,
        generation: u64,
        width: u32,
        height: u32,
        info: Vec<(String, String)>,
    },
    DocOpened {
        request_id: u64,
        generation: u64,
        page_count: usize,
        info: Vec<(String, String)>,
    },
    /// Binary frame payload holds `tri_count` triangles packed as 9 little-endian `f32` each (36 bytes/tri).
    StepMeshReady {
        request_id: u64,
        generation: u64,
        tri_count: usize,
    },
    CodeSpansReady {
        request_id: u64,
        generation: u64,
        spans: Option<Vec<CodeSpan>>,
    },
    Model3dReady {
        request_id: u64,
        generation: u64,
        vertices: u64,
        triangles: u64,
        bounds_min: [i32; 3],
        bounds_max: [i32; 3],
    },
    Error {
        request_id: u64,
        generation: u64,
        code: ErrorCode,
        message: String,
    },
    ShutdownAck,
}

/// Writes one framed message (JSON header + optional binary payload).
pub fn write_frame<T: Serialize>(
    w: &mut impl Write,
    header: &T,
    payload: &[u8],
) -> io::Result<()> {
    let hdr = serde_json::to_vec(header).map_err(io::Error::other)?;
    if hdr.len() > MAX_HEADER_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "header exceeds cap"));
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "payload exceeds cap"));
    }
    w.write_all(&(hdr.len() as u32).to_le_bytes())?;
    w.write_all(&hdr)?;
    w.write_all(&(payload.len() as u32).to_le_bytes())?;
    if !payload.is_empty() {
        w.write_all(payload)?;
    }
    w.flush()
}

/// Reads one framed message, validating header and payload caps before allocation.
/// Returns `Ok(None)` on clean EOF at a frame boundary.
pub fn read_frame<T: for<'de> Deserialize<'de>>(
    r: &mut impl Read,
) -> io::Result<Option<(T, Vec<u8>)>> {
    let mut len_buf = [0u8; 4];
    match r.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let hdr_len = u32::from_le_bytes(len_buf) as usize;
    if hdr_len == 0 || hdr_len > MAX_HEADER_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid header length"));
    }
    let mut hdr = vec![0u8; hdr_len];
    r.read_exact(&mut hdr)?;
    let header: T = serde_json::from_slice(&hdr)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    r.read_exact(&mut len_buf)?;
    let pay_len = u32::from_le_bytes(len_buf) as usize;
    if pay_len > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "payload exceeds cap"));
    }
    let mut payload = vec![0u8; pay_len];
    if pay_len > 0 {
        r.read_exact(&mut payload)?;
    }
    Ok(Some((header, payload)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip_and_bounds() {
        let req = Request::RenderRaster {
            request_id: 7,
            generation: 3,
            path: NativePath::from_path(Path::new("sample.png")),
            max_width: 512,
            max_height: 512,
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &req, &[1, 2, 3, 4]).unwrap();
        let (decoded, pay): (Request, Vec<u8>) = read_frame(&mut &buf[..]).unwrap().unwrap();
        assert_eq!(decoded, req);
        assert_eq!(pay, vec![1, 2, 3, 4]);

        // Oversized header length rejected before allocation.
        let bad = ((MAX_HEADER_BYTES as u32) + 1).to_le_bytes();
        assert!(read_frame::<Request>(&mut &bad[..]).is_err());
    }

    #[test]
    fn checked_rgba_rejects_overflow_and_zero() {
        assert_eq!(checked_rgba_len(100, 50).unwrap(), 100 * 50 * 4);
        assert!(checked_rgba_len(0, 10).is_err());
        assert!(checked_rgba_len(MAX_RASTER_DIM + 1, 10).is_err());
        assert!(checked_rgba_len(MAX_RASTER_DIM, MAX_RASTER_DIM).is_err());
    }

    #[test]
    fn native_path_roundtrip_and_nul_rejection() {
        let p = Path::new("dir/тест_file.png");
        let np = NativePath::from_path(p);
        assert_eq!(np.to_path_buf().unwrap(), p);
        assert!(NativePath::Utf8("bad\0path".into()).to_path_buf().is_err());
    }
}
