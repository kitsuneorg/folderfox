//! End-to-end subprocess IPC integration tests for `folderfox-preview-worker` (`FEN-011.2`).

use std::io::{BufReader, BufWriter};
use std::process::{Command, Stdio};

use folderfox_preview_protocol::{
    ErrorCode, NativePath, PROTOCOL_MAJOR, PROTOCOL_MINOR, Request, Response, read_frame,
    write_frame,
};

#[test]
fn subprocess_handshake_svg_corrupt_and_shutdown() {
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
            for cap in ["pdf:v1", "doc:v1", "figma:v1", "psd:v1", "step:v1", "code:v1", "svg:v1"] {
                assert!(capabilities.iter().any(|c| c == cap), "missing capability {cap}");
            }
        }
        other => panic!("expected HelloAck, got {other:?}"),
    }

    // 2) Valid SVG render + region render
    let dir = std::env::temp_dir().join(format!("folderfox-pworker-ipc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ok_svg = dir.join("ok.svg");
    std::fs::write(
        &ok_svg,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##,
    )
    .unwrap();

    write_frame(
        &mut stdin,
        &Request::SvgRender {
            request_id: 10,
            generation: 1,
            path: NativePath::from_path(&ok_svg),
            side: 40,
        },
        &[],
    )
    .unwrap();
    let (resp, bgra): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    match resp {
        Response::BgraReady { request_id, generation, width, height, info } => {
            assert_eq!((request_id, generation), (10, 1));
            assert_eq!((width, height), (40, 20));
            assert_eq!(bgra.len(), (width * height * 4) as usize);
            assert_eq!(&bgra[..4], &[0, 0, 255, 255]);
            assert_eq!(info[0].1, "20 × 10");
        }
        other => panic!("expected BgraReady, got {other:?}"),
    }

    write_frame(
        &mut stdin,
        &Request::SvgRenderRegion {
            request_id: 11,
            generation: 1,
            path: NativePath::from_path(&ok_svg),
            region: [0.0, 0.0, 0.5, 1.0],
            out_w: 16,
            out_h: 16,
        },
        &[],
    )
    .unwrap();
    let (reg_resp, reg_bgra): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    assert!(matches!(
        reg_resp,
        Response::BgraReady { request_id: 11, width: 16, height: 16, .. }
    ));
    assert_eq!(reg_bgra.len(), 16 * 16 * 4);

    // 3) Corrupt SVG returns Error::Corrupt and keeps worker alive
    let bad_svg = dir.join("bad.svg");
    std::fs::write(&bad_svg, b"corrupt-svg").unwrap();
    write_frame(
        &mut stdin,
        &Request::SvgRender {
            request_id: 12,
            generation: 2,
            path: NativePath::from_path(&bad_svg),
            side: 64,
        },
        &[],
    )
    .unwrap();
    let (err_resp, _): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    assert!(matches!(
        err_resp,
        Response::Error { request_id: 12, generation: 2, code: ErrorCode::Corrupt, .. }
    ));

    // 4) Out-of-process syntax highlighting & cache clearing over IPC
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
    write_frame(&mut stdin, &Request::SvgClearCache, &[]).unwrap();
    let (ack3, _): (Response, Vec<u8>) = read_frame(&mut stdout).unwrap().unwrap();
    assert_eq!(ack3, Response::OkAck);

    // 5) Clean Shutdown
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
