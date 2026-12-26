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

pub const PROTOCOL_MAJOR: u32 = 2;
pub const PROTOCOL_MINOR: u32 = 1;

/// Maximum JSON header size (1 MiB, accommodates code syntax span responses).
pub const MAX_HEADER_BYTES: usize = 1024 * 1024;
/// Largest PDF text response in the legacy JSON header (v1). Kept well below
/// `MAX_HEADER_BYTES` so the JSON-escaped text (up to 2x its raw UTF-8 length)
/// always fits.
pub const MAX_PDF_TEXT_BYTES: usize = 256 * 1024;
/// Largest PDF text payload sent as binary in protocol 2.1 (`Response::PdfTextV2`).
pub const MAX_PDF_TEXT_V2_BYTES: usize = 2 * 1024 * 1024;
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

/// Structured audio metadata from the isolated worker. Display labels and
/// localized units are added by the host (`src/viewers/audio.rs`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioMeta {
    pub duration_secs: Option<u64>,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u8>,
    pub bit_depth: Option<u8>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub year: Option<u32>,
    pub genre: Option<String>,
    pub track: Option<u32>,
    pub format: Option<String>,
}

/// Windows PE subsystem, kept structured so the host can localize its label.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeSubsystem {
    #[default]
    Unspecified,
    NativeDriver,
    Gui,
    Console,
    Os2Console,
    PosixConsole,
    WindowsCe,
    Efi,
    Xbox,
    WindowsBoot,
    Other(u16),
}

/// Structured PE metadata from the isolated worker. Display labels are added
/// by the host (`src/viewers/exe.rs`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeMeta {
    pub arch: String,
    pub subsystem: PeSubsystem,
    pub signed: bool,
    pub dotnet: bool,
    pub product: Option<String>,
    pub description: Option<String>,
    pub company: Option<String>,
    pub file_version: Option<String>,
    pub product_version: Option<String>,
    pub copyright: Option<String>,
    pub original_name: Option<String>,
    pub exports_count: Option<usize>,
    pub imports_count: Option<usize>,
}

/// Horizontal alignment of a spreadsheet cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SheetAlign {
    #[default]
    Auto,
    Left,
    Center,
    Right,
}

/// One spreadsheet cell with its text and look.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SheetCell {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub align: SheetAlign,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub color: Option<u32>,
    #[serde(default)]
    pub fill: Option<u32>,
    #[serde(default)]
    pub number: bool,
}

/// One worksheet of a spreadsheet, bounded to the preview's row/column caps.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SheetData {
    pub name: String,
    pub rows: Vec<Vec<SheetCell>>,
    /// Column widths in pixels as the file sets them: 0 hidden, negative
    /// unset (sized by the content). Empty when the file sets none.
    #[serde(default)]
    pub widths: Vec<f32>,
    #[serde(default)]
    pub truncated: bool,
}

/// Core document properties shown under a spreadsheet preview.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SheetMeta {
    pub title: Option<String>,
    pub author: Option<String>,
    pub modified_by: Option<String>,
    pub modified: Option<String>,
}

/// Result of `Request::SheetRead`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SheetResult {
    pub sheets: Vec<SheetData>,
    pub total_sheets: usize,
    pub meta: SheetMeta,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Request {
    Hello {
        major: u32,
        minor: u32,
        build_id: String,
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
    /// Protocol 2.1: extract bounded PDF text and send its UTF-8 bytes in the
    /// binary frame payload, followed by `Response::PdfTextV2`.
    ExtractPdfTextV2 {
        path: NativePath,
        max_bytes: u32,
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
    /// Parse an untrusted 3D model (`stl`, `obj`, `ply`, `3mf`, `gltf`, `glb`)
    /// and reply with `Response::StepMeshReady` carrying packed triangles.
    Model3dLoad {
        request_id: u64,
        generation: u64,
        path: NativePath,
        ext: String,
    },
    /// Decode an untrusted modern photo (`jxl`, `avif`, `heic`, `heif`, `jp2`,
    /// `j2k`, `jpx`, `jpf`, `j2c`, `jpc`) downscaled to fit `max_side`.
    PhotoDecode {
        request_id: u64,
        generation: u64,
        path: NativePath,
        max_side: u32,
    },
    /// Read untrusted audio tags and optional cover art through `lofty`,
    /// replying with `Response::AudioReady` (cover payload is BGRA8).
    AudioInspect {
        request_id: u64,
        generation: u64,
        path: NativePath,
        cover_max_side: u32,
    },
    /// Read untrusted PE headers and version resources through `pelite`,
    /// replying with `Response::PeReady`.
    PeInspect {
        request_id: u64,
        generation: u64,
        path: NativePath,
    },
    /// Read an untrusted spreadsheet (`xlsx`, `xlsm`, `ods`, `xls`) through
    /// `craft-xlsx` / `craft-ods` / `craft-xls`, replying with
    /// `Response::SheetReady` (JSON-encoded sheets in the binary payload).
    SheetRead {
        request_id: u64,
        generation: u64,
        path: NativePath,
        ext: String,
        decimal_comma: bool,
    },
    CodeHighlight {
        request_id: u64,
        generation: u64,
        text: String,
        name: String,
        ext: String,
        dark: bool,
    },
    SvgRender {
        request_id: u64,
        generation: u64,
        path: NativePath,
        side: u32,
    },
    SvgRenderRegion {
        request_id: u64,
        generation: u64,
        path: NativePath,
        region: [f32; 4],
        out_w: u32,
        out_h: u32,
    },
    SvgClearCache,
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
    /// Binary frame payload holds `byte_len` UTF-8 bytes of extracted text
    /// (at most `MAX_PDF_TEXT_V2_BYTES`).
    PdfTextV2 {
        byte_len: u32,
        truncated: bool,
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
    /// Shared by both STEP tessellation and 3D model loading (`Model3dLoad`).
    StepMeshReady {
        request_id: u64,
        generation: u64,
        tri_count: usize,
    },
    /// Binary frame payload holds BGRA8 cover art (`cover_w * cover_h * 4`
    /// bytes) when `cover_w > 0 && cover_h > 0`; otherwise the payload is empty.
    AudioReady {
        request_id: u64,
        generation: u64,
        meta: AudioMeta,
        cover_w: u32,
        cover_h: u32,
    },
    PeReady {
        request_id: u64,
        generation: u64,
        meta: PeMeta,
    },
    /// Binary frame payload holds JSON-encoded `Vec<SheetData>` with
    /// `sheet_count` entries (kept out of the 1 MiB JSON header cap).
    SheetReady {
        request_id: u64,
        generation: u64,
        sheet_count: usize,
        total_sheets: usize,
        meta: SheetMeta,
    },
    CodeSpansReady {
        request_id: u64,
        generation: u64,
        spans: Option<Vec<CodeSpan>>,
    },
    Error {
        request_id: u64,
        generation: u64,
        code: ErrorCode,
        message: String,
    },
    ShutdownAck,
}

/// Validates and decodes the binary payload of `Response::PdfTextV2`.
pub fn validate_pdf_text_v2(byte_len: u32, payload: &[u8]) -> Result<&str, String> {
    let expected = usize::try_from(byte_len).map_err(|_| "PDF text byte length overflows usize".to_string())?;
    if expected > MAX_PDF_TEXT_V2_BYTES {
        return Err(format!("PDF text payload {expected} bytes exceeds cap {MAX_PDF_TEXT_V2_BYTES}"));
    }
    if payload.len() != expected {
        return Err(format!("PDF text payload length {} != declared {expected}", payload.len()));
    }
    std::str::from_utf8(payload).map_err(|e| format!("PDF text payload is not valid UTF-8: {e}"))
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
        let req = Request::SvgRender {
            request_id: 7,
            generation: 3,
            path: NativePath::from_path(Path::new("sample.svg")),
            side: 512,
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

    #[test]
    fn audio_pe_sheet_roundtrip() {
        let requests = [
            Request::AudioInspect {
                request_id: 31,
                generation: 2,
                path: NativePath::from_path(Path::new("track.flac")),
                cover_max_side: 4096,
            },
            Request::PeInspect {
                request_id: 32,
                generation: 3,
                path: NativePath::from_path(Path::new("app.exe")),
            },
            Request::SheetRead {
                request_id: 33,
                generation: 4,
                path: NativePath::from_path(Path::new("book.xlsx")),
                ext: "xlsx".into(),
                decimal_comma: true,
            },
        ];
        for req in requests {
            let mut buf = Vec::new();
            write_frame(&mut buf, &req, &[5, 6]).unwrap();
            let (decoded, pay): (Request, Vec<u8>) = read_frame(&mut &buf[..]).unwrap().unwrap();
            assert_eq!(decoded, req);
            assert_eq!(pay, vec![5, 6]);
        }

        let meta = AudioMeta {
            duration_secs: Some(185),
            bitrate_kbps: Some(320),
            sample_rate_hz: Some(44_100),
            channels: Some(2),
            bit_depth: Some(16),
            title: Some("Track".into()),
            artist: Some("Artist".into()),
            album: Some("Album".into()),
            year: Some(2024),
            genre: Some("Rock".into()),
            track: Some(3),
            format: Some("flac".into()),
        };
        let responses = [
            (
                Response::AudioReady {
                    request_id: 31,
                    generation: 2,
                    meta,
                    cover_w: 2,
                    cover_h: 1,
                },
                vec![1u8, 2, 3, 4, 5, 6, 7, 8],
            ),
            (
                Response::PeReady {
                    request_id: 32,
                    generation: 3,
                    meta: PeMeta {
                        arch: "x64".into(),
                        subsystem: PeSubsystem::Console,
                        signed: true,
                        dotnet: false,
                        product: Some("FolderFox".into()),
                        description: None,
                        company: None,
                        file_version: Some("1.0".into()),
                        product_version: None,
                        copyright: None,
                        original_name: None,
                        exports_count: Some(2),
                        imports_count: Some(7),
                    },
                },
                Vec::new(),
            ),
            (
                Response::SheetReady {
                    request_id: 33,
                    generation: 4,
                    sheet_count: 1,
                    total_sheets: 1,
                    meta: SheetMeta { title: Some("Budget".into()), ..Default::default() },
                },
                serde_json::to_vec(&vec![SheetData {
                    name: "Data".into(),
                    rows: vec![vec![SheetCell {
                        text: "42".into(),
                        align: SheetAlign::Right,
                        bold: true,
                        italic: false,
                        color: Some(0x112233),
                        fill: Some(0xFFFF00),
                        number: true,
                    }]],
                    widths: vec![80.0],
                    truncated: false,
                }])
                .unwrap(),
            ),
        ];
        for (resp, payload) in responses {
            let mut buf = Vec::new();
            write_frame(&mut buf, &resp, &payload).unwrap();
            let (decoded, pay): (Response, Vec<u8>) = read_frame(&mut &buf[..]).unwrap().unwrap();
            assert_eq!(decoded, resp);
            assert_eq!(pay, payload);
        }
    }

    #[test]
    fn model3d_load_and_photo_decode_roundtrip() {
        let cases = [
            Request::Model3dLoad {
                request_id: 21,
                generation: 4,
                path: NativePath::from_path(Path::new("trimesh.glb")),
                ext: "glb".into(),
            },
            Request::PhotoDecode {
                request_id: 22,
                generation: 5,
                path: NativePath::from_path(Path::new("photo.avif")),
                max_side: 1024,
            },
        ];
        for req in cases {
            let mut buf = Vec::new();
            write_frame(&mut buf, &req, &[9, 8, 7]).unwrap();
            let (decoded, pay): (Request, Vec<u8>) = read_frame(&mut &buf[..]).unwrap().unwrap();
            assert_eq!(decoded, req);
            assert_eq!(pay, vec![9, 8, 7]);
        }
    }

    #[test]
    fn pdf_text_v2_frames_payloads_over_256_kib_and_validates_utf8() {
        assert_eq!(PROTOCOL_MINOR, 1);
        let text = "PDF текст 0123456789 ".repeat(28_000);
        assert!(text.len() > MAX_PDF_TEXT_BYTES, "test text must exceed the v1 cap: {}", text.len());
        assert!(text.len() <= MAX_PDF_TEXT_V2_BYTES);

        let path = NativePath::from_path(Path::new("long.pdf"));
        let req = Request::ExtractPdfTextV2 { path: path.clone(), max_bytes: text.len() as u32 };
        let mut req_buf = Vec::new();
        write_frame(&mut req_buf, &req, &[]).unwrap();
        let (decoded_req, req_pay): (Request, Vec<u8>) = read_frame(&mut &req_buf[..]).unwrap().unwrap();
        assert_eq!(decoded_req, req);
        assert!(req_pay.is_empty());

        let resp = Response::PdfTextV2 { byte_len: text.len() as u32, truncated: true };
        let mut resp_buf = Vec::new();
        write_frame(&mut resp_buf, &resp, text.as_bytes()).unwrap();
        let (decoded_resp, payload): (Response, Vec<u8>) = read_frame(&mut &resp_buf[..]).unwrap().unwrap();
        assert_eq!(decoded_resp, resp);
        assert!(payload.len() > MAX_PDF_TEXT_BYTES);
        assert_eq!(validate_pdf_text_v2(text.len() as u32, &payload).unwrap(), text);

        assert!(validate_pdf_text_v2(1, b"ab").is_err());
        assert!(validate_pdf_text_v2(2, &[0xff, 0xfe]).is_err());
        assert!(validate_pdf_text_v2((MAX_PDF_TEXT_V2_BYTES + 1) as u32, &[]).is_err());
    }
}
