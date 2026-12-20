//! Isolated out-of-process preview worker (`FEN-011`).
//!
//! Communicates over stdin/stdout using `folderfox-preview-protocol` framed IPC.
//! Hosts all heavy untrusted document/CAD/design/syntax decoders out-of-process:
//! PDF (`hayro`), Office documents (`wordcraft-*`, `deckcraft-*`), Figma
//! (`figcraft-*`), PSD/PSB (`craft-psd`), STEP CAD (`truck-*`), syntax
//! highlighting (`syntect` + `two-face`), raster images, and 3D models.

mod av1;
mod code;
mod docrender;
mod figma;
mod pdf;
mod psd;
mod step;

use std::collections::HashSet;
use std::io;

use folderfox_preview_protocol::{
    ErrorCode, MAX_RASTER_DIM, PROTOCOL_MAJOR, PROTOCOL_MINOR, Request, Response, checked_rgba_len,
    read_frame, write_frame,
};

const MAX_INPUT_FILE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_MODEL_TRIANGLES: u64 = 5_000_000;
const BUILD_ID: &str = env!("CARGO_PKG_VERSION");

/// Hardens the worker process on Unix/Linux (`FEN-011.6`):
/// - Closes any accidentally inherited file descriptors above stderr (`3..1024`).
/// - On Linux: sets `PR_SET_NO_NEW_PRIVS`, binds worker lifetime to parent via
///   `PR_SET_PDEATHSIG(SIGTERM)`, and caps virtual address space via `RLIMIT_AS`.
#[cfg(unix)]
fn apply_unix_isolation() {
    unsafe {
        for fd in 3..1024 {
            libc::close(fd);
        }
    }
    #[cfg(target_os = "linux")]
    unsafe {
        let _ = libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
        let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0);
        // 3 GiB virtual memory ceiling protects the desktop from zip/document bombs.
        const MEM_CAP: libc::rlim_t = 3 * 1024 * 1024 * 1024;
        let mut rl = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        if libc::getrlimit(libc::RLIMIT_AS, &mut rl) == 0 {
            let capped = if rl.rlim_max == libc::RLIM_INFINITY {
                MEM_CAP
            } else {
                rl.rlim_max.min(MEM_CAP)
            };
            rl.rlim_cur = capped;
            let _ = libc::setrlimit(libc::RLIMIT_AS, &rl);
        }
    }
}

fn inspect_model3d(request_id: u64, generation: u64, path: &std::path::Path) -> (Response, Vec<u8>) {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return (
                Response::Error { request_id, generation, code: ErrorCode::NotFound, message: e.to_string() },
                Vec::new(),
            );
        }
        Err(e) => {
            return (
                Response::Error { request_id, generation, code: ErrorCode::Internal, message: e.to_string() },
                Vec::new(),
            );
        }
    };
    if meta.len() > MAX_INPUT_FILE_BYTES {
        return (
            Response::Error {
                request_id,
                generation,
                code: ErrorCode::LimitExceeded,
                message: format!("3D model size {} exceeds worker limit", meta.len()),
            },
            Vec::new(),
        );
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let (vertices, triangles, mut bmin, mut bmax) = match ext.as_str() {
        "stl" => {
            let Ok(mut f) = std::fs::File::open(path) else {
                return (
                    Response::Error { request_id, generation, code: ErrorCode::Internal, message: "open failed".into() },
                    Vec::new(),
                );
            };
            let Ok(mesh) = stl_io::read_stl(&mut f) else {
                return (
                    Response::Error { request_id, generation, code: ErrorCode::Corrupt, message: "invalid STL".into() },
                    Vec::new(),
                );
            };
            let tris = mesh.faces.len() as u64;
            if tris > MAX_MODEL_TRIANGLES {
                return (
                    Response::Error { request_id, generation, code: ErrorCode::LimitExceeded, message: "too many triangles".into() },
                    Vec::new(),
                );
            }
            let mut mn = [f32::INFINITY; 3];
            let mut mx = [f32::NEG_INFINITY; 3];
            for v in &mesh.vertices {
                for i in 0..3 {
                    mn[i] = mn[i].min(v[i]);
                    mx[i] = mx[i].max(v[i]);
                }
            }
            (mesh.vertices.len() as u64, tris, mn, mx)
        }
        "obj" => {
            let Ok(file) = std::fs::File::open(path) else {
                return (
                    Response::Error { request_id, generation, code: ErrorCode::NotFound, message: "cannot open OBJ".into() },
                    Vec::new(),
                );
            };
            use std::io::Read as _;
            let mut reader = io::BufReader::new(file.take(MAX_INPUT_FILE_BYTES));
            let Ok((models, _)) = tobj::load_obj_buf(
                &mut reader,
                &tobj::LoadOptions { triangulate: true, ..Default::default() },
                |_| Ok((Vec::new(), Default::default())),
            ) else {
                return (
                    Response::Error { request_id, generation, code: ErrorCode::Corrupt, message: "invalid OBJ".into() },
                    Vec::new(),
                );
            };
            let mut verts = 0u64;
            let mut tris = 0u64;
            let mut mn = [f32::INFINITY; 3];
            let mut mx = [f32::NEG_INFINITY; 3];
            for m in &models {
                verts += (m.mesh.positions.len() / 3) as u64;
                tris += (m.mesh.indices.len() / 3) as u64;
                if tris > MAX_MODEL_TRIANGLES {
                    return (
                        Response::Error { request_id, generation, code: ErrorCode::LimitExceeded, message: "too many triangles".into() },
                        Vec::new(),
                    );
                }
                for chunk in m.mesh.positions.as_chunks::<3>().0 {
                    for i in 0..3 {
                        mn[i] = mn[i].min(chunk[i]);
                        mx[i] = mx[i].max(chunk[i]);
                    }
                }
            }
            (verts, tris, mn, mx)
        }
        _ => {
            return (
                Response::Error { request_id, generation, code: ErrorCode::Unsupported, message: format!("unsupported 3D ext '{ext}'") },
                Vec::new(),
            );
        }
    };
    if !bmin[0].is_finite() {
        bmin = [0.0; 3];
        bmax = [0.0; 3];
    }
    let scale = |v: f32| (v * 1000.0).clamp(i32::MIN as f32, i32::MAX as f32) as i32;
    (
        Response::Model3dReady {
            request_id,
            generation,
            vertices,
            triangles,
            bounds_min: [scale(bmin[0]), scale(bmin[1]), scale(bmin[2])],
            bounds_max: [scale(bmax[0]), scale(bmax[1]), scale(bmax[2])],
        },
        Vec::new(),
    )
}

fn render_raster(
    request_id: u64,
    generation: u64,
    path: &std::path::Path,
    max_width: u32,
    max_height: u32,
) -> (Response, Vec<u8>) {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return (
                Response::Error { request_id, generation, code: ErrorCode::NotFound, message: e.to_string() },
                Vec::new(),
            );
        }
        Err(e) => {
            return (
                Response::Error { request_id, generation, code: ErrorCode::Internal, message: e.to_string() },
                Vec::new(),
            );
        }
    };
    if meta.len() > MAX_INPUT_FILE_BYTES {
        return (
            Response::Error {
                request_id,
                generation,
                code: ErrorCode::LimitExceeded,
                message: format!("file size {} exceeds worker limit", meta.len()),
            },
            Vec::new(),
        );
    }

    let mut reader = match image::ImageReader::open(path).and_then(|r| r.with_guessed_format()) {
        Ok(r) => r,
        Err(e) => {
            return (
                Response::Error { request_id, generation, code: ErrorCode::Corrupt, message: e.to_string() },
                Vec::new(),
            );
        }
    };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let img = match reader.decode() {
        Ok(i) => i,
        Err(e) => {
            return (
                Response::Error { request_id, generation, code: ErrorCode::Corrupt, message: e.to_string() },
                Vec::new(),
            );
        }
    };
    let source_width = img.width();
    let source_height = img.height();
    let cap_w = max_width.clamp(1, MAX_RASTER_DIM);
    let cap_h = max_height.clamp(1, MAX_RASTER_DIM);
    let resized = if source_width > cap_w || source_height > cap_h {
        img.thumbnail(cap_w, cap_h)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    if let Err(msg) = checked_rgba_len(w, h) {
        return (
            Response::Error { request_id, generation, code: ErrorCode::LimitExceeded, message: msg },
            Vec::new(),
        );
    }
    (
        Response::RasterReady {
            request_id,
            generation,
            width: w,
            height: h,
            source_width,
            source_height,
        },
        rgba.into_raw(),
    )
}

type BgraWithInfo = ((u32, u32, Vec<u8>), Vec<(String, String)>);

fn bgra_response(
    request_id: u64,
    generation: u64,
    res: Result<BgraWithInfo, String>,
) -> (Response, Vec<u8>) {
    match res {
        Ok(((w, h, px), info)) => match checked_rgba_len(w, h) {
            Ok(expected) if px.len() == expected => (
                Response::BgraReady { request_id, generation, width: w, height: h, info },
                px,
            ),
            Ok(_) => (
                Response::Error {
                    request_id,
                    generation,
                    code: ErrorCode::Internal,
                    message: "bgra buffer length mismatch".into(),
                },
                Vec::new(),
            ),
            Err(msg) => (
                Response::Error { request_id, generation, code: ErrorCode::LimitExceeded, message: msg },
                Vec::new(),
            ),
        },
        Err(message) => (
            Response::Error { request_id, generation, code: ErrorCode::Corrupt, message },
            Vec::new(),
        ),
    }
}

fn cancelled_err(request_id: u64, generation: u64) -> Response {
    Response::Error {
        request_id,
        generation,
        code: ErrorCode::Cancelled,
        message: "cancelled".into(),
    }
}

fn invalid_path_err(request_id: u64, generation: u64, message: String) -> Response {
    Response::Error { request_id, generation, code: ErrorCode::InvalidRequest, message }
}

/// Debug-only hooks so the client's timeout/crash handling can be tested
/// (`FOLDERFOX_WORKER_TEST_HANG=1` / `FOLDERFOX_WORKER_TEST_CRASH=1`). Not compiled
/// into release builds.
#[cfg(debug_assertions)]
struct TestHooks {
    hang: bool,
    crash: bool,
}

#[cfg(debug_assertions)]
impl TestHooks {
    fn from_env() -> Self {
        let on = |k: &str| std::env::var_os(k).is_some_and(|v| v == "1");
        Self { hang: on("FOLDERFOX_WORKER_TEST_HANG"), crash: on("FOLDERFOX_WORKER_TEST_CRASH") }
    }

    fn run(&self) {
        if self.crash {
            std::process::exit(1);
        }
        if self.hang {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
    }
}

fn main() {
    // Read before the sandbox is applied.
    #[cfg(debug_assertions)]
    let hooks = TestHooks::from_env();
    #[cfg(unix)]
    apply_unix_isolation();
    if std::env::args_os().nth(1).is_some_and(|a| a == "--av1") {
        std::process::exit(av1::run());
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut writer = io::BufWriter::new(stdout.lock());
    let mut cancelled: HashSet<u64> = HashSet::new();

    while let Ok(Some((req, _payload))) = read_frame::<Request>(&mut reader) {
        #[cfg(debug_assertions)]
        if !matches!(req, Request::Hello { .. } | Request::Shutdown) {
            hooks.run();
        }
        match req {
            Request::Hello { major, .. } => {
                if major != PROTOCOL_MAJOR {
                    let _ = write_frame(
                        &mut writer,
                        &Response::Error {
                            request_id: 0,
                            generation: 0,
                            code: ErrorCode::IncompatibleProtocol,
                            message: format!(
                                "incompatible protocol major {major} (worker expects {PROTOCOL_MAJOR})"
                            ),
                        },
                        &[],
                    );
                    break;
                }
                let _ = write_frame(
                    &mut writer,
                    &Response::HelloAck {
                        major: PROTOCOL_MAJOR,
                        minor: PROTOCOL_MINOR,
                        build_id: BUILD_ID.to_string(),
                        capabilities: vec![
                            "raster:v1".into(),
                            "pdf:v1".into(),
                            "doc:v1".into(),
                            "figma:v1".into(),
                            "psd:v1".into(),
                            "step:v1".into(),
                            "code:v1".into(),
                            "model3d:v1".into(),
                        ],
                    },
                    &[],
                );
            }
            Request::Cancel { request_id } => {
                cancelled.insert(request_id);
            }
            Request::RenderRaster { request_id, generation, path, max_width, max_height } => {
                if cancelled.remove(&request_id) {
                    let _ = write_frame(&mut writer, &cancelled_err(request_id, generation), &[]);
                    continue;
                }
                match path.to_path_buf() {
                    Ok(p) => {
                        let (resp, bytes) = render_raster(request_id, generation, &p, max_width, max_height);
                        let _ = write_frame(&mut writer, &resp, &bytes);
                    }
                    Err(msg) => {
                        let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                    }
                }
            }
            Request::RenderPdfPage { request_id, generation, path, page_index, max_side } => {
                if cancelled.remove(&request_id) {
                    let _ = write_frame(&mut writer, &cancelled_err(request_id, generation), &[]);
                    continue;
                }
                match path.to_path_buf() {
                    Ok(p) => match pdf::render_page_rgba(&p, page_index as usize, max_side) {
                        Ok((page_count, width, height, bytes)) => match checked_rgba_len(width, height) {
                            Ok(_) => {
                                let _ = write_frame(
                                    &mut writer,
                                    &Response::PdfPageReady {
                                        request_id,
                                        generation,
                                        page_index,
                                        page_count,
                                        width,
                                        height,
                                    },
                                    &bytes,
                                );
                            }
                            Err(message) => {
                                let _ = write_frame(
                                    &mut writer,
                                    &Response::Error {
                                        request_id,
                                        generation,
                                        code: ErrorCode::LimitExceeded,
                                        message,
                                    },
                                    &[],
                                );
                            }
                        },
                        Err(message) => {
                            let _ = write_frame(
                                &mut writer,
                                &Response::Error {
                                    request_id,
                                    generation,
                                    code: ErrorCode::Corrupt,
                                    message,
                                },
                                &[],
                            );
                        }
                    },
                    Err(msg) => {
                        let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                    }
                }
            }
            Request::PdfInfo { request_id, generation, path } => {
                if cancelled.remove(&request_id) {
                    let _ = write_frame(&mut writer, &cancelled_err(request_id, generation), &[]);
                    continue;
                }
                match path.to_path_buf() {
                    Ok(p) => match pdf::info(&p) {
                        Ok((page_count, info)) => {
                            let _ = write_frame(
                                &mut writer,
                                &Response::DocOpened { request_id, generation, page_count, info },
                                &[],
                            );
                        }
                        Err(message) => {
                            let _ = write_frame(
                                &mut writer,
                                &Response::Error {
                                    request_id,
                                    generation,
                                    code: ErrorCode::Corrupt,
                                    message,
                                },
                                &[],
                            );
                        }
                    },
                    Err(msg) => {
                        let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                    }
                }
            }
            Request::PdfRenderRegion { request_id, generation, path, page_index, region, out_w, out_h } => {
                if cancelled.remove(&request_id) {
                    let _ = write_frame(&mut writer, &cancelled_err(request_id, generation), &[]);
                    continue;
                }
                match path.to_path_buf() {
                    Ok(p) => {
                        let (resp, bytes) = bgra_response(
                            request_id,
                            generation,
                            pdf::render_region_bgra(&p, page_index as usize, region, out_w, out_h)
                                .map(|bgra| (bgra, Vec::new())),
                        );
                        let _ = write_frame(&mut writer, &resp, &bytes);
                    }
                    Err(msg) => {
                        let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                    }
                }
            }
            Request::PdfClearCache => {
                pdf::clear_cache();
                let _ = write_frame(&mut writer, &Response::OkAck, &[]);
            }
            Request::PdfText { path, max_bytes } => match path.to_path_buf() {
                Ok(p) => match pdf::extract_text(&p, max_bytes) {
                    Ok(text) => {
                        let _ = write_frame(&mut writer, &Response::PdfText { text }, &[]);
                    }
                    Err(message) => {
                        let _ = write_frame(
                            &mut writer,
                            &Response::Error {
                                request_id: 0,
                                generation: 0,
                                code: ErrorCode::Corrupt,
                                message,
                            },
                            &[],
                        );
                    }
                },
                Err(msg) => {
                    let _ = write_frame(&mut writer, &invalid_path_err(0, 0, msg), &[]);
                }
            },
            Request::DocOpen { request_id, generation, path } => {
                if cancelled.remove(&request_id) {
                    let _ = write_frame(&mut writer, &cancelled_err(request_id, generation), &[]);
                    continue;
                }
                match path.to_path_buf() {
                    Ok(p) => match docrender::open(&p) {
                        Ok((page_count, info)) => {
                            let _ = write_frame(
                                &mut writer,
                                &Response::DocOpened { request_id, generation, page_count, info },
                                &[],
                            );
                        }
                        Err(message) => {
                            let _ = write_frame(
                                &mut writer,
                                &Response::Error {
                                    request_id,
                                    generation,
                                    code: ErrorCode::Corrupt,
                                    message,
                                },
                                &[],
                            );
                        }
                    },
                    Err(msg) => {
                        let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                    }
                }
            }
            Request::DocRenderPage { request_id, generation, path, page_index, side } => {
                if cancelled.remove(&request_id) {
                    let _ = write_frame(&mut writer, &cancelled_err(request_id, generation), &[]);
                    continue;
                }
                match path.to_path_buf() {
                    Ok(p) => {
                        let (resp, bytes) = bgra_response(
                            request_id,
                            generation,
                            docrender::render_page(&p, page_index as usize, side)
                                .map(|bgra| (bgra, Vec::new())),
                        );
                        let _ = write_frame(&mut writer, &resp, &bytes);
                    }
                    Err(msg) => {
                        let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                    }
                }
            }
            Request::DocClearCache => {
                docrender::clear_cache();
                let _ = write_frame(&mut writer, &Response::OkAck, &[]);
            }
            Request::FigmaRender { request_id, generation, path, side } => {
                if cancelled.remove(&request_id) {
                    let _ = write_frame(&mut writer, &cancelled_err(request_id, generation), &[]);
                    continue;
                }
                match path.to_path_buf() {
                    Ok(p) => {
                        let (resp, bytes) =
                            bgra_response(request_id, generation, figma::render(&p, side));
                        let _ = write_frame(&mut writer, &resp, &bytes);
                    }
                    Err(msg) => {
                        let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                    }
                }
            }
            Request::PsdLoad { request_id, generation, path } => {
                if cancelled.remove(&request_id) {
                    let _ = write_frame(&mut writer, &cancelled_err(request_id, generation), &[]);
                    continue;
                }
                match path.to_path_buf() {
                    Ok(p) => {
                        let (resp, bytes) = bgra_response(request_id, generation, psd::load(&p));
                        let _ = write_frame(&mut writer, &resp, &bytes);
                    }
                    Err(msg) => {
                        let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                    }
                }
            }
            Request::StepTessellate { request_id, generation, path } => {
                if cancelled.remove(&request_id) {
                    let _ = write_frame(&mut writer, &cancelled_err(request_id, generation), &[]);
                    continue;
                }
                match path.to_path_buf() {
                    Ok(p) => match step::tessellate_packed(&p) {
                        Ok((tri_count, payload)) => {
                            let _ = write_frame(
                                &mut writer,
                                &Response::StepMeshReady { request_id, generation, tri_count },
                                &payload,
                            );
                        }
                        Err(message) => {
                            let _ = write_frame(
                                &mut writer,
                                &Response::Error {
                                    request_id,
                                    generation,
                                    code: ErrorCode::Corrupt,
                                    message,
                                },
                                &[],
                            );
                        }
                    },
                    Err(msg) => {
                        let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                    }
                }
            }
            Request::CodeHighlight { request_id, generation, text, name, ext, dark } => {
                if cancelled.remove(&request_id) {
                    let _ = write_frame(&mut writer, &cancelled_err(request_id, generation), &[]);
                    continue;
                }
                let spans = code::highlight(&text, &name, &ext, dark);
                let _ = write_frame(
                    &mut writer,
                    &Response::CodeSpansReady { request_id, generation, spans },
                    &[],
                );
            }
            Request::InspectModel3d { request_id, generation, path } => {
                if cancelled.remove(&request_id) {
                    let _ = write_frame(&mut writer, &cancelled_err(request_id, generation), &[]);
                    continue;
                }
                match path.to_path_buf() {
                    Ok(p) => {
                        let (resp, bytes) = inspect_model3d(request_id, generation, &p);
                        let _ = write_frame(&mut writer, &resp, &bytes);
                    }
                    Err(msg) => {
                        let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                    }
                }
            }
            Request::Shutdown => {
                let _ = write_frame(&mut writer, &Response::ShutdownAck, &[]);
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use folderfox_preview_protocol::NativePath;

    #[test]
    fn renders_valid_png_and_rejects_corrupt_file_without_panicking() {
        let dir = std::env::temp_dir().join(format!("folderfox-pworker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let png_path = dir.join("ok.png");
        let img = image::RgbaImage::from_pixel(16, 8, image::Rgba([10, 20, 30, 255]));
        img.save(&png_path).unwrap();

        let (resp, bytes) = render_raster(1, 2, &png_path, 8, 8);
        match resp {
            Response::RasterReady {
                request_id,
                generation,
                width,
                height,
                source_width,
                source_height,
            } => {
                assert_eq!((request_id, generation), (1, 2));
                assert_eq!((source_width, source_height), (16, 8));
                assert!(width <= 8 && height <= 8);
                assert_eq!(bytes.len(), (width * height * 4) as usize);
            }
            other => panic!("expected RasterReady, got {other:?}"),
        }

        let bad_path = dir.join("corrupt.png");
        std::fs::write(&bad_path, b"not a real png").unwrap();
        let (err_resp, err_bytes) = render_raster(2, 2, &bad_path, 64, 64);
        assert!(matches!(err_resp, Response::Error { code: ErrorCode::Corrupt, .. }));
        assert!(err_bytes.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = NativePath::from_path(&png_path);
    }
}
