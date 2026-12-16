//! Linux file clipboard owner: `folderfox --clipboard-serve`.
//!
//! wl-copy / xclip serve one MIME type per call, so a copied file would only
//! paste as `file:///...` text. This helper takes clipboard ownership and
//! offers every target at once, like Thunar does:
//! `x-special/gnome-copied-files` (copy/cut flag + URIs) for file managers and
//! plain absolute paths (one per line) under the usual text targets, plus
//! `text/uri-list` so apps that accept files paste the file itself. The
//! setting `clipboard_files` (on by default) drops uri-list for the rare
//! app that would paste `file:///...` into a text field.
//! It runs until another app takes the clipboard, then exits.
//!
//! Protocol: the parent writes the request to stdin (see `encode_request`),
//! the helper prints `ok\n` on stdout once it owns the clipboard, or `fail\n`.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Also offer `text/uri-list` (setting `General::clipboard_files`).
static OFFER_URI_LIST: AtomicBool = AtomicBool::new(true);

pub fn set_offer_uri_list(on: bool) {
    OFFER_URI_LIST.store(on, Ordering::Relaxed);
}

pub fn offer_uri_list() -> bool {
    OFFER_URI_LIST.load(Ordering::Relaxed)
}

/// X11 payloads are served in one piece (no INCR); larger ones are refused.
const X11_MAX_PAYLOAD: usize = 256 * 1024;

/// The data offered on the clipboard.
#[derive(Debug, PartialEq, Eq)]
pub struct Payloads {
    /// `x-special/gnome-copied-files`: "copy\n" or "cut\n" + URIs joined by "\n".
    pub gnome: Vec<u8>,
    /// Plain absolute paths, one per line, not URI-encoded.
    pub plain: Vec<u8>,
    /// `text/uri-list` (CRLF-separated URIs), only when asked for.
    pub uri_list: Option<Vec<u8>>,
}

impl Payloads {
    pub fn build(paths: &[PathBuf], cut: bool, uri_list: bool, uri_of: impl Fn(&Path) -> String) -> Self {
        let uris: Vec<String> = paths.iter().map(|p| uri_of(p)).collect();
        let gnome = format!("{}\n{}", if cut { "cut" } else { "copy" }, uris.join("\n")).into_bytes();
        let mut plain = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            if i > 0 {
                plain.push(b'\n');
            }
            plain.extend_from_slice(p.as_os_str().as_bytes());
        }
        let uri_list = uri_list.then(|| format!("{}\r\n", uris.join("\r\n")).into_bytes());
        Self { gnome, plain, uri_list }
    }

    fn total(&self) -> usize {
        self.gnome.len() + self.plain.len() + self.uri_list.as_ref().map_or(0, Vec::len)
    }
}

pub const MAX_REQUEST_BYTES: usize = 8 << 20;

/// Request for the helper: "cut" or "copy", " uri" when `text/uri-list` is
/// wanted too, "\n", then the raw paths, each NUL-terminated.
pub fn encode_request(paths: &[PathBuf], cut: bool, uri_list: bool) -> Vec<u8> {
    let mut out =
        format!("{}{}\n", if cut { "cut" } else { "copy" }, if uri_list { " uri" } else { "" }).into_bytes();
    for p in paths {
        out.extend_from_slice(p.as_os_str().as_bytes());
        out.push(0);
    }
    out
}

/// Returns (paths, cut, uri_list). Rejects truncated or oversize requests.
pub fn decode_request(data: &[u8]) -> Option<(Vec<PathBuf>, bool, bool)> {
    if data.len() > MAX_REQUEST_BYTES {
        return None;
    }
    let nl = data.iter().position(|&b| b == b'\n')?;
    let (cut, uri_list) = match &data[..nl] {
        b"cut" => (true, false),
        b"copy" => (false, false),
        b"cut uri" => (true, true),
        b"copy uri" => (false, true),
        _ => return None,
    };
    let body = &data[nl + 1..];
    // Every path must end with NUL; missing trailing NUL indicates truncation.
    let body = body.strip_suffix(&[0])?;
    if body.is_empty() {
        return None;
    }
    let mut paths = Vec::new();
    for s in body.split(|&b| b == 0) {
        if s.is_empty() {
            return None;
        }
        paths.push(PathBuf::from(OsStr::from_bytes(s).to_os_string()));
    }
    (!paths.is_empty()).then_some((paths, cut, uri_list))
}

/// Helper entry point; returns the process exit code.
pub fn run() -> i32 {
    let mut data = Vec::new();
    if std::io::stdin().take((MAX_REQUEST_BYTES + 1) as u64).read_to_end(&mut data).is_err() {
        return report(false);
    }
    if data.len() > MAX_REQUEST_BYTES {
        return report(false);
    }
    let Some((paths, cut, uri_list)) = decode_request(&data) else { return report(false) };
    let payloads = Payloads::build(&paths, cut, uri_list, crate::ops::uri_encode);
    let set = |v: &str| std::env::var_os(v).is_some_and(|x| !x.is_empty());
    if set("WAYLAND_DISPLAY") && serve_wayland(&payloads) {
        return 0;
    }
    if set("DISPLAY") && serve_x11(&payloads) {
        return 0;
    }
    report(false)
}

fn report(ok: bool) -> i32 {
    let mut out = std::io::stdout();
    let _ = out.write_all(if ok { b"ok\n" } else { b"fail\n" });
    let _ = out.flush();
    if ok { 0 } else { 1 }
}

/// Wayland MIME targets in Thunar-compatible order. Plain-text targets always
/// carry raw paths (`p.plain`), never `file:///...` URIs.
pub(crate) fn wayland_targets(p: &Payloads) -> Vec<(&'static str, &[u8])> {
    let mut out = Vec::with_capacity(4);
    if let Some(uris) = &p.uri_list {
        out.push(("text/uri-list", uris.as_slice()));
    }
    out.push(("x-special/gnome-copied-files", p.gnome.as_slice()));
    out.push(("text/plain;charset=utf-8", p.plain.as_slice()));
    out.push(("UTF8_STRING", p.plain.as_slice()));
    out
}

/// Serves through the data-control protocol. False when it is unavailable
/// (nothing was announced yet); true once served until the selection was lost.
fn serve_wayland(p: &Payloads) -> bool {
    use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
    let mut opts = Options::new();
    opts.foreground(true);
    // wl-clipboard-rs treats `text/uri-list` as text and would otherwise mirror
    // `file:///...` into `text/plain;charset=utf-8`, `UTF8_STRING`, `STRING` and
    // `TEXT`. Advertise the exact Thunar-compatible targets explicitly instead.
    opts.omit_additional_text_mime_types(true);
    let sources: Vec<MimeSource> = wayland_targets(p)
        .into_iter()
        .map(|(mime, bytes)| MimeSource {
            source: Source::Bytes(bytes.into()),
            mime_type: MimeType::Specific(mime.into()),
        })
        .collect();
    let prepared = opts.prepare_copy_multi(sources);
    let Ok(prepared) = prepared else { return false };
    report(true);
    let _ = prepared.serve();
    true
}

/// Own CLIPBOARD selection owner on X11. False when it could not start.
fn serve_x11(p: &Payloads) -> bool {
    if p.total() > X11_MAX_PAYLOAD {
        return false;
    }
    match x11_owner(p) {
        Ok(()) => true,
        Err(_) => false,
    }
}

type X11Result<T> = Result<T, Box<dyn std::error::Error>>;

fn x11_owner(p: &Payloads) -> X11Result<()> {
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::*;
    use x11rb::wrapper::ConnectionExt as _;
    use x11rb::{CURRENT_TIME, NONE};

    let (conn, screen_num) = x11rb::connect(None)?;
    let screen = &conn.setup().roots[screen_num];
    let win = conn.generate_id()?;
    conn.create_window(
        0,
        win,
        screen.root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    let atom = |name: &str| -> X11Result<Atom> { Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom) };
    let clipboard = atom("CLIPBOARD")?;
    let targets = atom("TARGETS")?;
    let timestamp = atom("TIMESTAMP")?;
    let utf8 = atom("UTF8_STRING")?;
    let text = atom("TEXT")?;
    let plain_utf8 = atom("text/plain;charset=utf-8")?;
    let plain = atom("text/plain")?;
    let gnome = atom("x-special/gnome-copied-files")?;
    let uri_list = atom("text/uri-list")?;

    // A server timestamp for the ownership claim (CURRENT_TIME is discouraged).
    conn.change_property8(PropMode::APPEND, win, AtomEnum::WM_NAME, AtomEnum::STRING, &[])?;
    conn.flush()?;
    let own_time = loop {
        if let Event::PropertyNotify(e) = conn.wait_for_event()? {
            break e.time;
        }
    };
    let own_time = if own_time == 0 { CURRENT_TIME } else { own_time };

    conn.set_selection_owner(win, clipboard, own_time)?;
    if conn.get_selection_owner(clipboard)?.reply()?.owner != win {
        return Err("could not own CLIPBOARD".into());
    }
    report(true);

    // (target, property type, bytes)
    let latin1: Vec<u8> = String::from_utf8_lossy(&p.plain)
        .chars()
        .map(|c| if (c as u32) < 256 { c as u32 as u8 } else { b'?' })
        .collect();
    let mut table: Vec<(Atom, Atom, &[u8])> = Vec::with_capacity(7);
    if let Some(uris) = &p.uri_list {
        table.push((uri_list, uri_list, uris));
    }
    table.push((gnome, gnome, &p.gnome));
    table.extend([
        (plain_utf8, plain_utf8, &p.plain[..]),
        (utf8, utf8, &p.plain[..]),
        (plain, plain, &p.plain[..]),
        (text, utf8, &p.plain[..]),
        (AtomEnum::STRING.into(), AtomEnum::STRING.into(), &latin1[..]),
    ]);

    loop {
        match conn.wait_for_event()? {
            Event::SelectionClear(e) if e.selection == clipboard => return Ok(()),
            Event::SelectionRequest(req) => {
                // Old clients leave the property unset: the target doubles as it.
                let prop = if req.property == NONE { req.target } else { req.property };
                let mut reply_prop = prop;
                if req.selection != clipboard {
                    reply_prop = NONE;
                } else if req.target == targets {
                    let mut list: Vec<Atom> = vec![targets, timestamp];
                    list.extend(table.iter().map(|t| t.0));
                    conn.change_property32(PropMode::REPLACE, req.requestor, prop, AtomEnum::ATOM, &list)?;
                } else if req.target == timestamp {
                    conn.change_property32(PropMode::REPLACE, req.requestor, prop, AtomEnum::INTEGER, &[own_time])?;
                } else if let Some((_, ty, data)) = table.iter().find(|t| t.0 == req.target) {
                    conn.change_property8(PropMode::REPLACE, req.requestor, prop, *ty, data)?;
                } else {
                    reply_prop = NONE;
                }
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: req.time,
                    requestor: req.requestor,
                    selection: req.selection,
                    target: req.target,
                    property: reply_prop,
                };
                conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)?;
                conn.flush()?;
            }
            _ => {}
        }
    }
}

/// Reads the helper's one-line answer (see module docs); false on anything but "ok".
pub fn wait_ack(mut out: impl Read + Send + 'static, limit: std::time::Duration) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16];
        let n = out.read(&mut buf).unwrap_or(0);
        let _ = tx.send(buf[..n].starts_with(b"ok"));
    });
    rx.recv_timeout(limit).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_rejects_truncated_and_oversize_requests() {
        let ok = encode_request(&[PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")], false, true);
        let (paths, cut, uri) = decode_request(&ok).unwrap();
        assert_eq!(paths, vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]);
        assert!(!cut && uri);
        // Truncated before final NUL must be rejected.
        assert!(decode_request(&ok[..ok.len() - 1]).is_none());
        // Empty entry between NULs must be rejected.
        assert!(decode_request(b"copy\n/tmp/a\0\0").is_none());
        // Oversize payload must be rejected.
        let mut big = b"copy\n".to_vec();
        big.resize(MAX_REQUEST_BYTES + 1, b'a');
        big.push(0);
        assert!(decode_request(&big).is_none());
    }

    #[test]
    fn wayland_targets_keep_plain_paths_out_of_uri_list() {
        let paths = vec![PathBuf::from("/home/user/1 день.pdf")];
        let p = Payloads::build(&paths, false, true, crate::ops::uri_encode);
        let targets = wayland_targets(&p);
        let mimes: Vec<&str> = targets.iter().map(|(m, _)| *m).collect();
        assert_eq!(
            mimes,
            ["text/uri-list", "x-special/gnome-copied-files", "text/plain;charset=utf-8", "UTF8_STRING"]
        );
        for (mime, bytes) in targets {
            let text = std::str::from_utf8(bytes).unwrap();
            if matches!(mime, "text/plain;charset=utf-8" | "UTF8_STRING") {
                assert_eq!(text, "/home/user/1 день.pdf", "{mime} must not contain file:// URI");
            } else if mime == "text/uri-list" {
                assert!(text.starts_with("file:///home/user/1%20") && text.ends_with("\r\n"));
            }
        }
    }
}
