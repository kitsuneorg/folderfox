//! End-to-end subprocess IPC integration tests for `folderfox-preview-worker` (`FEN-011.2`).

use std::io::{BufReader, BufWriter};
use std::process::{Command, Stdio};

use folderfox_preview_protocol::{
    ErrorCode, NativePath, PROTOCOL_MAJOR, PROTOCOL_MINOR, Request, Response, read_frame,
    write_frame,
};

#[test]
fn subprocess_handshake_raster_cancel_corrupt_and_shutdown() {
    let exe = env!("CARGO_BIN_EXE_folderfox-preview-worker");
    let mut child = Command::new(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn folderfox-preview-worker");

    let mut stdin = BufWriter::new(child.stdin.take().unwrap());
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    // 1) Hello handshake
    write_frame(
        &mut stdin,
        &Request::Hello {
            major: PROTOCOL_MAJOR,
            minor: PROTOCOL_MINOR,
            build_id: "test".into(),
        },
        &[],
    )
    .unwrap();
    let (ack, pay): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    assert!(pay.is_empty());
    match ack {
        Response::HelloAck { major, capabilities, .. } => {
            assert_eq!(major, PROTOCOL_MAJOR);
            for cap in ["raster:v1", "pdf:v1", "doc:v1", "figma:v1", "psd:v1", "step:v1", "code:v1", "model3d:v1"] {
                assert!(capabilities.iter().any(|c| c == cap), "missing capability {cap}");
            }
        }
        other => panic!("expected HelloAck, got {other:?}"),
    }

    // 2) Valid PNG render
    let dir = std::env::temp_dir().join(format!("folderfox-pworker-ipc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ok_png = dir.join("ok.png");
    image::RgbaImage::from_pixel(24, 12, image::Rgba([255, 0, 128, 255]))
        .save(&ok_png)
        .unwrap();

    write_frame(
        &mut stdin,
        &Request::RenderRaster {
            request_id: 10,
            generation: 1,
            path: NativePath::from_path(&ok_png),
            max_width: 12,
            max_height: 12,
        },
        &[],
    )
    .unwrap();
    let (resp, rgba): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    match resp {
        Response::RasterReady { request_id, generation, width, height, source_width, source_height } => {
            assert_eq!((request_id, generation), (10, 1));
            assert_eq!((source_width, source_height), (24, 12));
            assert!(width <= 12 && height <= 12);
            assert_eq!(rgba.len(), (width * height * 4) as usize);
        }
        other => panic!("expected RasterReady, got {other:?}"),
    }

    // 3) Pre-cancelled request returns Cancelled without decoding
    write_frame(&mut stdin, &Request::Cancel { request_id: 11 }, &[]).unwrap();
    write_frame(
        &mut stdin,
        &Request::RenderRaster {
            request_id: 11,
            generation: 1,
            path: NativePath::from_path(&ok_png),
            max_width: 12,
            max_height: 12,
        },
        &[],
    )
    .unwrap();
    let (cancel_resp, _): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    assert!(matches!(
        cancel_resp,
        Response::Error { request_id: 11, code: ErrorCode::Cancelled, .. }
    ));

    // 4) Corrupt file returns Error::Corrupt and keeps worker alive
    let bad_png = dir.join("bad.png");
    std::fs::write(&bad_png, b"corrupt-bytes").unwrap();
    write_frame(
        &mut stdin,
        &Request::RenderRaster {
            request_id: 12,
            generation: 2,
            path: NativePath::from_path(&bad_png),
            max_width: 64,
            max_height: 64,
        },
        &[],
    )
    .unwrap();
    let (err_resp, _): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    assert!(matches!(
        err_resp,
        Response::Error { request_id: 12, generation: 2, code: ErrorCode::Corrupt, .. }
    ));

    // 5) Out-of-process syntax highlighting & cache clearing over IPC
    write_frame(
        &mut stdin,
        &Request::CodeHighlight {
            request_id: 13,
            generation: 3,
            text: "fn main() { let x = 42; }\n".into(),
            name: "main.rs".into(),
            ext: "rs".into(),
            dark: true,
        },
        &[],
    )
    .unwrap();
    let (hl_resp, _): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    match hl_resp {
        Response::CodeSpansReady { request_id: 13, generation: 3, spans: Some(s) } => {
            assert!(!s.is_empty());
        }
        other => panic!("expected CodeSpansReady with spans, got {other:?}"),
    }
    write_frame(&mut stdin, &Request::PdfClearCache, &[]).unwrap();
    let (ack1, _): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    assert_eq!(ack1, Response::OkAck);
    write_frame(&mut stdin, &Request::DocClearCache, &[]).unwrap();
    let (ack2, _): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    assert_eq!(ack2, Response::OkAck);

    // 6) Clean Shutdown
    write_frame(&mut stdin, &Request::Shutdown, &[]).unwrap();
    let (bye, _): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    assert_eq!(bye, Response::ShutdownAck);

    let status = child.wait().unwrap();
    assert!(status.success());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn incompatible_major_version_is_rejected_cleanly() {
    let exe = env!("CARGO_BIN_EXE_folderfox-preview-worker");
    let mut child = Command::new(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn folderfox-preview-worker");

    let mut stdin = BufWriter::new(child.stdin.take().unwrap());
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    write_frame(
        &mut stdin,
        &Request::Hello { major: PROTOCOL_MAJOR + 99, minor: 0, build_id: "bad".into() },
        &[],
    )
    .unwrap();
    let (resp, _): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    assert!(matches!(resp, Response::Error { code: ErrorCode::IncompatibleProtocol, .. }));
    let _ = child.wait();
}
