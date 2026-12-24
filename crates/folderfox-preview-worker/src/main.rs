//! Isolated out-of-process preview worker (`FEN-011`).
//!
//! Communicates over stdin/stdout using `folderfox-preview-protocol` framed IPC.
//! Hosts all heavy untrusted document/CAD/design/syntax/SVG decoders out-of-process:
//! PDF (`hayro`), Office documents (`wordcraft-*`, `deckcraft-*`), Figma
//! (`figcraft-*`), PSD/PSB (`craft-psd`), STEP CAD (`truck-*`), SVG/SVGZ (`resvg`),
//! AV1 (`rav1d`), and syntax highlighting (`syntect` + `two-face`).

mod av1;
mod code;
mod docrender;
mod figma;
mod pdf;
mod psd;
mod step;
mod svg;

use std::io;

use folderfox_preview_protocol::{
    ErrorCode, PROTOCOL_MAJOR, PROTOCOL_MINOR, Request, Response, checked_rgba_len, read_frame,
    write_frame,
};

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
                Response::Error {
                    request_id,
                    generation,
                    code: ErrorCode::LimitExceeded,
                    message: msg,
                },
                Vec::new(),
            ),
        },
        Err(message) => (
            Response::Error { request_id, generation, code: ErrorCode::Corrupt, message },
            Vec::new(),
        ),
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
                            "pdf:v1".into(),
                            "doc:v1".into(),
                            "figma:v1".into(),
                            "psd:v1".into(),
                            "step:v1".into(),
                            "code:v1".into(),
                            "svg:v1".into(),
                        ],
                    },
                    &[],
                );
            }
            Request::RenderPdfPage { request_id, generation, path, page_index, max_side } => {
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
            Request::PdfInfo { request_id, generation, path } => match path.to_path_buf() {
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
            },
            Request::PdfRenderRegion { request_id, generation, path, page_index, region, out_w, out_h } => {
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
            Request::DocOpen { request_id, generation, path } => match path.to_path_buf() {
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
            },
            Request::DocRenderPage { request_id, generation, path, page_index, side } => {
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
            Request::FigmaRender { request_id, generation, path, side } => match path.to_path_buf() {
                Ok(p) => {
                    let (resp, bytes) = bgra_response(request_id, generation, figma::render(&p, side));
                    let _ = write_frame(&mut writer, &resp, &bytes);
                }
                Err(msg) => {
                    let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                }
            },
            Request::PsdLoad { request_id, generation, path } => match path.to_path_buf() {
                Ok(p) => {
                    let (resp, bytes) = bgra_response(request_id, generation, psd::load(&p));
                    let _ = write_frame(&mut writer, &resp, &bytes);
                }
                Err(msg) => {
                    let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                }
            },
            Request::StepTessellate { request_id, generation, path } => match path.to_path_buf() {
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
            },
            Request::CodeHighlight { request_id, generation, text, name, ext, dark } => {
                let spans = code::highlight(&text, &name, &ext, dark);
                let _ = write_frame(
                    &mut writer,
                    &Response::CodeSpansReady { request_id, generation, spans },
                    &[],
                );
            }
            Request::SvgRender { request_id, generation, path, side } => match path.to_path_buf() {
                Ok(p) => {
                    let (resp, bytes) = bgra_response(request_id, generation, svg::render(&p, side));
                    let _ = write_frame(&mut writer, &resp, &bytes);
                }
                Err(msg) => {
                    let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                }
            },
            Request::SvgRenderRegion { request_id, generation, path, region, out_w, out_h } => {
                match path.to_path_buf() {
                    Ok(p) => {
                        let (resp, bytes) = bgra_response(
                            request_id,
                            generation,
                            svg::render_region(&p, region, out_w, out_h).map(|bgra| (bgra, Vec::new())),
                        );
                        let _ = write_frame(&mut writer, &resp, &bytes);
                    }
                    Err(msg) => {
                        let _ = write_frame(&mut writer, &invalid_path_err(request_id, generation, msg), &[]);
                    }
                }
            }
            Request::SvgClearCache => {
                svg::clear_cache();
                let _ = write_frame(&mut writer, &Response::OkAck, &[]);
            }
            Request::Shutdown => {
                let _ = write_frame(&mut writer, &Response::ShutdownAck, &[]);
                break;
            }
        }
    }
}
