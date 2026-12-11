//! `folderfox --portal`: a headless xdg-desktop-portal backend implementing
//! `org.freedesktop.impl.portal.FileChooser`. Every request runs
//! `folderfox --pick` (JSON request on stdin, see `picker.rs`) and reads one JSON line back.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Kills the picker child by pid; the pid is cleared (under the lock) before
/// the child is reaped, so a stale pid is never signalled.
#[derive(Clone, Default)]
struct PickerPid(Arc<Mutex<i32>>);

impl PickerPid {
    fn kill(&self) {
        if let Ok(g) = self.0.lock()
            && *g > 0
        {
            // SAFETY: plain kill(2) on a child we own and have not reaped yet.
            unsafe { libc::kill(*g, libc::SIGTERM) };
        }
    }
    fn set(&self, pid: i32) {
        if let Ok(mut g) = self.0.lock() {
            *g = pid;
        }
    }
}

/// Kills the picker if the request future is dropped before it finished.
struct KillOnDrop(PickerPid);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        self.0.kill();
    }
}

use serde::{Deserialize, Serialize};
use zbus::{ObjectPath, OwnedVariant, Variant};

pub const BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.folderfox";
pub const OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";

/// Picker window answers longer than this are treated as garbage.
const MAX_REPLY: u64 = 4 << 20;

/// One file-type filter: a name and glob (kind 0) or MIME (kind 1) patterns.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Filter {
    pub name: String,
    pub patterns: Vec<(u32, String)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Open,
    Save,
    SaveFiles,
}

/// What the portal asks the picker window to do (passed as one JSON line on stdin).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PickRequest {
    pub mode: Mode,
    pub title: String,
    pub app_id: String,
    pub accept_label: String,
    pub multiple: bool,
    pub directory: bool,
    pub filters: Vec<Filter>,
    /// Index into `filters` of the initially selected filter.
    pub current_filter: Option<usize>,
    pub current_name: String,
    pub current_folder: String,
    pub current_file: String,
    /// SaveFiles: names of the files to create in the chosen folder.
    pub files: Vec<String>,
}

/// The picker's single stdout line.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PickResult {
    pub uris: Vec<String>,
    pub cancelled: bool,
    /// Index of the filter that was selected when accepting.
    pub filter: Option<usize>,
}

// ---- pure helpers ---------------------------------------------------------

/// `file://` URI with percent-encoding of everything but unreserved chars and `/`.
pub fn path_to_uri(path: &std::path::Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A plain file name: no separators, NUL, empty, `.` or `..`.
pub fn safe_file_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\0'])
}

/// Bytes of an `ay` path (NUL-terminated per the portal spec) as a string.
pub fn bytes_to_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn get<T>(opts: &HashMap<String, OwnedVariant>, key: &str) -> Option<T>
where
    T: TryFrom<Variant<'static>>,
{
    let v = opts.get(key)?.try_clone().ok()?;
    T::try_from(Variant::from(v)).ok()
}

fn parse_filter((name, pats): (String, Vec<(u32, String)>)) -> Filter {
    Filter { name, patterns: pats }
}

/// Reads the portal `options` dict into a request.
pub fn parse_options(
    mode: Mode,
    app_id: &str,
    title: &str,
    opts: &HashMap<String, OwnedVariant>,
) -> PickRequest {
    let filters: Vec<Filter> = get::<Vec<(String, Vec<(u32, String)>)>>(opts, "filters")
        .unwrap_or_default()
        .into_iter()
        .map(parse_filter)
        .collect();
    let cur: Option<Filter> = get::<(String, Vec<(u32, String)>)>(opts, "current_filter").map(parse_filter);
    let current_filter = cur.and_then(|c| {
        filters.iter().position(|f| *f == c).or_else(|| filters.iter().position(|f| f.name == c.name))
    });
    let bytes = |key: &str| get::<Vec<u8>>(opts, key).map(|b| bytes_to_string(&b)).unwrap_or_default();
    let files = get::<Vec<Vec<u8>>>(opts, "files")
        .unwrap_or_default()
        .iter()
        .map(|b| bytes_to_string(b))
        .filter(|n| safe_file_name(n))
        .collect();
    PickRequest {
        mode,
        title: title.to_string(),
        app_id: app_id.to_string(),
        accept_label: get::<String>(opts, "accept_label").unwrap_or_default(),
        multiple: get::<bool>(opts, "multiple").unwrap_or(false),
        directory: get::<bool>(opts, "directory").unwrap_or(false),
        filters,
        current_filter,
        current_name: get::<String>(opts, "current_name").unwrap_or_default(),
        current_folder: if mode == Mode::SaveFiles && !opts.contains_key("current_folder") {
            bytes("folder")
        } else {
            bytes("current_folder")
        },
        current_file: bytes("current_file"),
        files,
    }
}

/// Parses the picker's stdout line.
pub fn parse_reply(line: &str) -> Option<PickResult> {
    serde_json::from_str(line.trim()).ok()
}

// ---- D-Bus service --------------------------------------------------------

type Results = HashMap<String, OwnedVariant>;

/// `org.freedesktop.impl.portal.Request` for one running picker.
struct RequestObj {
    pid: PickerPid,
    closed: Arc<AtomicBool>,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl RequestObj {
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.pid.kill();
    }
}

struct FileChooser;

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl FileChooser {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        4
    }

    async fn open_file(
        &self,
        handle: ObjectPath<'_>,
        app_id: &str,
        _parent_window: &str,
        title: &str,
        options: HashMap<String, OwnedVariant>,
        #[zbus(object_server)] server: &zbus::ObjectServer,
    ) -> zbus::fdo::Result<(u32, Results)> {
        let req = parse_options(Mode::Open, app_id, title, &options);
        Ok(run_request(handle, req, server).await)
    }

    async fn save_file(
        &self,
        handle: ObjectPath<'_>,
        app_id: &str,
        _parent_window: &str,
        title: &str,
        options: HashMap<String, OwnedVariant>,
        #[zbus(object_server)] server: &zbus::ObjectServer,
    ) -> zbus::fdo::Result<(u32, Results)> {
        let req = parse_options(Mode::Save, app_id, title, &options);
        Ok(run_request(handle, req, server).await)
    }

    async fn save_files(
        &self,
        handle: ObjectPath<'_>,
        app_id: &str,
        _parent_window: &str,
        title: &str,
        options: HashMap<String, OwnedVariant>,
        #[zbus(object_server)] server: &zbus::ObjectServer,
    ) -> zbus::fdo::Result<(u32, Results)> {
        let req = parse_options(Mode::SaveFiles, app_id, title, &options);
        Ok(run_request(handle, req, server).await)
    }
}

/// Runs the picker for one request; returns `(response, results)`.
async fn run_request(
    handle: ObjectPath<'_>,
    req: PickRequest,
    server: &zbus::ObjectServer,
) -> (u32, Results) {
    let json = match serde_json::to_string(&req) {
        Ok(j) => j,
        Err(_) => return (2, Results::new()),
    };
    let pid = PickerPid::default();
    let _guard = KillOnDrop(pid.clone());
    let (tx_start, rx_start) = futures::channel::oneshot::channel::<bool>();
    let (tx, rx) = futures::channel::oneshot::channel();
    let thread_pid = pid.clone();
    // The picker is spawned from its own thread: PDEATHSIG is tied to the
    // spawning thread, which therefore must outlive the child.
    std::thread::spawn(move || {
        use std::os::unix::process::CommandExt;
        let spawned = std::env::current_exe().and_then(|exe| {
            let mut cmd = Command::new(exe);
            cmd.arg("--pick").stdin(Stdio::piped()).stdout(Stdio::piped());
            // SAFETY: only async-signal-safe libc calls between fork and exec.
            unsafe {
                let parent = libc::getpid();
                cmd.pre_exec(move || {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    if libc::getppid() != parent {
                        libc::_exit(1);
                    }
                    Ok(())
                });
            }
            cmd.spawn()
        });
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                eprintln!("folderfox portal: cannot start the picker: {e}");
                let _ = tx_start.send(false);
                let _ = tx.send(String::new());
                return;
            }
        };
        thread_pid.set(child.id() as i32);
        let _ = tx_start.send(true);
        if let Some(mut stdin) = child.stdin.take() {
            let _ = std::io::Write::write_all(&mut stdin, json.as_bytes());
            let _ = std::io::Write::write_all(&mut stdin, b"\n");
        }
        let mut line = String::new();
        if let Some(stdout) = child.stdout.take() {
            let _ = BufReader::new(std::io::Read::take(stdout, MAX_REPLY)).read_line(&mut line);
        }
        thread_pid.set(0);
        let _ = child.wait();
        let _ = tx.send(line);
    });
    if !rx_start.await.unwrap_or(false) {
        return (2, Results::new());
    }
    let closed = Arc::new(AtomicBool::new(false));
    let path = handle.to_owned();
    let registered = matches!(
        server.at(&path, RequestObj { pid: pid.clone(), closed: closed.clone() }).await,
        Ok(None)
    );
    if !registered {
        pid.kill();
        return (2, Results::new());
    }
    let line = rx.await.unwrap_or_default();
    let _ = server.remove::<RequestObj, _>(&path).await;

    if closed.load(Ordering::SeqCst) {
        return (1, Results::new());
    }
    match parse_reply(&line) {
        Some(r) if r.cancelled => (1, Results::new()),
        Some(r) if !r.uris.is_empty() => (0, build_results(&req, &r)),
        _ => (2, Results::new()),
    }
}

fn build_results(req: &PickRequest, r: &PickResult) -> Results {
    let mut out = Results::new();
    if let Ok(v) = OwnedVariant::try_from(Variant::from(r.uris.clone())) {
        out.insert("uris".into(), v);
    }
    if let Some(f) = r.filter.and_then(|i| req.filters.get(i)) {
        let pats: Vec<(u32, String)> = f.patterns.clone();
        if let Ok(v) = OwnedVariant::try_from(Variant::from((f.name.clone(), pats))) {
            out.insert("current_filter".into(), v);
        }
    }
    out
}

/// Entry point of `folderfox --portal`; returns the process exit code.
pub fn run() -> i32 {
    let res: zbus::Result<()> = zbus::block_on(async {
        let _conn = zbus::connection::Builder::session()
            .name(BUS_NAME)
            .serve_at(OBJECT_PATH, FileChooser)
            .build()
            .await?;
        std::future::pending::<()>().await;
        Ok(())
    });
    match res {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("folderfox --portal: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ov<T: Into<Variant<'static>>>(v: T) -> OwnedVariant {
        OwnedVariant::try_from(v.into()).unwrap()
    }

    #[test]
    fn uri_encoding() {
        let uri = path_to_uri(std::path::Path::new("/home/a b/ф#1.txt"));
        assert_eq!(uri, "file:///home/a%20b/%D1%84%231.txt");
    }

    #[test]
    fn nul_terminated_bytes() {
        assert_eq!(bytes_to_string(b"/tmp/x\0"), "/tmp/x");
        assert_eq!(bytes_to_string(b"/tmp/y"), "/tmp/y");
        assert_eq!(bytes_to_string(b"\0"), "");
    }

    #[test]
    fn open_options() {
        let mut o: HashMap<String, OwnedVariant> = HashMap::new();
        o.insert("multiple".into(), ov(true));
        o.insert("accept_label".into(), ov("Pick"));
        o.insert("current_folder".into(), ov(b"/srv/data\0".to_vec()));
        let png = ("Images".to_string(), vec![(0u32, "*.png".to_string()), (1u32, "image/jpeg".to_string())]);
        let all = ("All".to_string(), vec![(0u32, "*".to_string())]);
        o.insert("filters".into(), ov(vec![png.clone(), all]));
        o.insert("current_filter".into(), ov(png));
        let r = parse_options(Mode::Open, "org.x.App", "Open", &o);
        assert!(r.multiple && !r.directory);
        assert_eq!(r.accept_label, "Pick");
        assert_eq!(r.current_folder, "/srv/data");
        assert_eq!(r.filters.len(), 2);
        assert_eq!(r.filters[0].patterns[1], (1, "image/jpeg".to_string()));
        assert_eq!(r.current_filter, Some(0));
    }

    #[test]
    fn save_files_options() {
        let mut o: HashMap<String, OwnedVariant> = HashMap::new();
        o.insert("current_folder".into(), ov(b"/tmp\0".to_vec()));
        o.insert("files".into(), ov(vec![b"a.txt\0".to_vec(), b"b.txt\0".to_vec()]));
        let r = parse_options(Mode::SaveFiles, "", "Save", &o);
        assert_eq!(r.files, vec!["a.txt", "b.txt"]);
        assert_eq!(r.current_folder, "/tmp");
    }

    #[test]
    fn save_files_rejects_traversal() {
        let mut o: HashMap<String, OwnedVariant> = HashMap::new();
        o.insert("current_folder".into(), ov(b"/tmp\0".to_vec()));
        let names = vec![b"../x\0".to_vec(), b"..\0".to_vec(), b".\0".to_vec(), b"a/b\0".to_vec(), b"ok.txt\0".to_vec()];
        o.insert("files".into(), ov(names));
        let r = parse_options(Mode::SaveFiles, "", "Save", &o);
        assert_eq!(r.files, vec!["ok.txt"]);
        assert!(!safe_file_name("a\0b") && !safe_file_name(""));
    }

    #[test]
    fn json_round_trip() {
        let req = PickRequest {
            mode: Mode::Save,
            current_name: "x.txt".into(),
            filters: vec![Filter { name: "T".into(), patterns: vec![(0, "*.txt".into())] }],
            ..Default::default()
        };
        let back: PickRequest = serde_json::from_str(&serde_json::to_string(&req).unwrap()).unwrap();
        assert_eq!(back, req);
        let r = parse_reply("{\"uris\":[\"file:///a\"],\"filter\":0}\n").unwrap();
        assert_eq!(r.uris, vec!["file:///a"]);
        assert!(parse_reply("{\"cancelled\":true}").unwrap().cancelled);
        assert!(parse_reply("garbage").is_none());
        let res = build_results(&req, &r);
        assert!(res.contains_key("uris") && res.contains_key("current_filter"));
    }
}
