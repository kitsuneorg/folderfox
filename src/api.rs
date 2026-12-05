//! Unified Local JSON API for automation, launchers, and scripts.
//!
//! Accessible via:
//! - CLI (`folderfox --api '<json>'` or `folderfox --api -` reading stdin) over the
//!   authenticated loopback IPC channel in [`crate::instance`].
//! - Windows `WM_COPYDATA` (`dwData == 0x464E_5252`, `"FNRR"`) sent to the
//!   hidden message-only window titled `"FolderFoxApi"` (class `"FolderFoxJsonApiWindow"`).
//!
//! Supported v1 commands:
//! - `{"v":1,"cmd":"state"}` — open windows, tabs, active paths, selections
//! - `{"v":1,"cmd":"open","path":"...","new_tab":false,"select":["file.txt"]}`
//! - `{"v":1,"cmd":"commands"}` — safe command IDs and descriptions
//! - `{"v":1,"cmd":"run","id":"ToggleHidden"}` — runs a safe non-destructive command

use std::path::PathBuf;

use gpui_kit::App;
use serde::{Deserialize, Serialize};

pub const API_VERSION: u32 = 1;
/// Hard upper bound on a single JSON API payload (64 KiB, matches `WM_COPYDATA`).
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Maximum number of entries in `select` per request.
pub const MAX_SELECT_ITEMS: usize = 1024;
/// Maximum byte length of a single path / command id field.
pub const MAX_FIELD_BYTES: usize = 4096;
/// `WM_COPYDATA` `dwData` magic tag ("FNRR").
#[cfg(windows)]
pub const WM_COPYDATA_MAGIC: usize = 0x464E_5252;

#[derive(Clone, Debug, Deserialize)]
pub struct ApiRequest {
    #[serde(default = "default_version")]
    pub v: u32,
    pub cmd: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub new_tab: bool,
    #[serde(default)]
    pub select: Vec<String>,
    #[serde(default)]
    pub id: Option<String>,
}

fn default_version() -> u32 {
    API_VERSION
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiResponse {
    pub v: u32,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ApiResponse {
    pub fn ok(data: serde_json::Value) -> Self {
        Self { v: API_VERSION, ok: true, data: Some(data), error: None }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self { v: API_VERSION, ok: false, data: None, error: Some(msg.into()) }
    }
}

/// Commands the external automation API may run. This is an allowlist of
/// harmless navigation / view / selection / tab commands: anything that opens or
/// executes files, mutates the file system, talks to the network, changes
/// settings or launches tools (terminal, git, cloud, LocalSend, ...) is absent
/// on purpose, so untrusted local callers cannot trigger it.
const ALLOWED_COMMANDS: &[&str] = &[
    // navigation
    "GoUp",
    "GoBack",
    "GoForward",
    "Refresh",
    "FocusAddress",
    // selection / cursor
    "SelectPrev",
    "SelectNext",
    "SelectFirst",
    "SelectLast",
    "SelectPageUp",
    "SelectPageDown",
    "SelectLeft",
    "SelectRight",
    "ExtendPrev",
    "ExtendNext",
    "ExtendFirst",
    "ExtendLast",
    "ExtendPageUp",
    "ExtendPageDown",
    "ExtendLeft",
    "ExtendRight",
    "SelectAll",
    "ClearSelection",
    // tabs and panes
    "NewTab",
    "CloseTab",
    "ReopenTab",
    "NextTab",
    "PrevTab",
    "ToggleDual",
    "SwitchSide",
    // view toggles
    "ZoomIn",
    "ZoomOut",
    "ZoomReset",
    "ToggleHidden",
    "ToggleFilters",
    "ToggleFocusMode",
    "ToggleRail",
    "TogglePreview",
    "ModeCanvasFirst",
    "ModePrecision",
    "ModeGallery",
    "FocusFilter",
    "FocusSearch",
];

pub fn is_safe_command(id: &str) -> bool {
    ALLOWED_COMMANDS.contains(&id) && crate::keymap::actions().iter().any(|c| c.id == id)
}

/// Accepts only plain local absolute paths for the `open` command: no UNC
/// (`\\server\share`, `//server`), no URIs (`scheme://`), no device or
/// extended namespaces (`\\?\`, `\\.\`). Relative paths are rejected too.
pub fn is_plain_local_path(p: &str) -> bool {
    let p = p.trim();
    if p.is_empty() || p.contains("://") || p.contains('\0') {
        return false;
    }
    if p.starts_with("\\\\") || p.starts_with("//") || p.starts_with("\\/") || p.starts_with("/\\") {
        return false; // UNC, device (\\?\, \\.\) and extended-length prefixes
    }
    let b = p.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
    drive || (!cfg!(windows) && p.starts_with('/'))
}

/// Parses and validates a raw JSON request string with strict size and input bounds.
pub fn parse_request(raw: &str) -> Result<ApiRequest, ApiResponse> {
    if raw.len() > MAX_REQUEST_BYTES {
        return Err(ApiResponse::err(format!(
            "request exceeds max size ({MAX_REQUEST_BYTES} bytes)"
        )));
    }
    let req: ApiRequest = serde_json::from_str(raw.trim())
        .map_err(|e| ApiResponse::err(format!("invalid json: {e}")))?;
    if req.v != API_VERSION {
        return Err(ApiResponse::err(format!(
            "unsupported api version {} (expected {API_VERSION})",
            req.v
        )));
    }
    if req.select.len() > MAX_SELECT_ITEMS {
        return Err(ApiResponse::err(format!(
            "select list exceeds max length ({MAX_SELECT_ITEMS})"
        )));
    }
    if let Some(p) = &req.path
        && (p.len() > MAX_FIELD_BYTES || p.contains('\0')) {
            return Err(ApiResponse::err("invalid 'path' field"));
        }
    if let Some(id) = &req.id
        && (id.len() > MAX_FIELD_BYTES || id.contains('\0')) {
            return Err(ApiResponse::err("invalid 'id' field"));
        }
    if req.select.iter().any(|s| s.len() > MAX_FIELD_BYTES || s.contains('\0')) {
        return Err(ApiResponse::err("invalid 'select' entry"));
    }
    Ok(req)
}

/// Executes a JSON API request on the GPUI main thread and returns the JSON line.
pub fn handle_json(raw: &str, cx: &mut App) -> String {
    let resp = match parse_request(raw) {
        Ok(req) => execute(req, cx),
        Err(e) => e,
    };
    serde_json::to_string(&resp).unwrap_or_else(|_| r#"{"v":1,"ok":false,"error":"serialize failed"}"#.into())
}

fn execute(req: ApiRequest, cx: &mut App) -> ApiResponse {
    match req.cmd.as_str() {
        "state" => {
            let snap = crate::workspace::api_state(cx);
            ApiResponse::ok(snap)
        }
        "open" => {
            let Some(path_str) = req.path.filter(|s| !s.trim().is_empty()) else {
                return ApiResponse::err("missing 'path' field");
            };
            if !is_plain_local_path(&path_str) {
                return ApiResponse::err("'path' must be a plain local absolute path (no UNC, URI or device paths)");
            }
            let path = PathBuf::from(path_str);
            let select = req.select.first().cloned();
            crate::workspace::api_open(path, req.new_tab, select, cx);
            ApiResponse::ok(serde_json::json!({ "opened": true }))
        }
        "commands" => {
            let list: Vec<serde_json::Value> = crate::keymap::actions()
                .into_iter()
                .filter(|c| is_safe_command(c.id))
                .map(|c| {
                    serde_json::json!({
                        "id": c.id,
                        "label": c.label,
                        "group": c.group,
                        "shortcut": crate::keymap::shortcut(c.id, cx),
                    })
                })
                .collect();
            ApiResponse::ok(serde_json::Value::Array(list))
        }
        "run" => {
            let Some(id) = req.id.as_deref().filter(|s| !s.trim().is_empty()) else {
                return ApiResponse::err("missing 'id' field");
            };
            if !is_safe_command(id) {
                return ApiResponse::err(format!("command '{id}' is unknown or blocked for API execution"));
            }
            match crate::workspace::api_run_command(id, cx) {
                Ok(()) => ApiResponse::ok(serde_json::json!({ "ran": id })),
                Err(e) => ApiResponse::err(e),
            }
        }
        other => ApiResponse::err(format!("unknown cmd '{other}'")),
    }
}

/// CLI entrypoint for `folderfox --api '<json>'` or `folderfox --api -`.
pub fn run_cli(arg: &str) -> i32 {
    let payload = if arg == "-" {
        use std::io::Read as _;
        let mut s = String::new();
        if let Err(e) = std::io::stdin().take((MAX_REQUEST_BYTES + 1) as u64).read_to_string(&mut s) {
            eprintln!("{}", serde_json::to_string(&ApiResponse::err(e.to_string())).unwrap_or_default());
            return 1;
        }
        s
    } else {
        arg.to_string()
    };
    if let Err(err_resp) = parse_request(&payload) {
        println!("{}", serde_json::to_string(&err_resp).unwrap_or_default());
        return 1;
    }
    match crate::instance::send_api(&payload) {
        Ok(reply) => {
            println!("{reply}");
            let ok = serde_json::from_str::<ApiResponse>(&reply).is_ok_and(|r| r.ok);
            if ok { 0 } else { 1 }
        }
        Err(e) => {
            println!("{}", serde_json::to_string(&ApiResponse::err(e)).unwrap_or_default());
            1
        }
    }
}

/// Windows `WM_COPYDATA` listener on a hidden message-only window (`FolderFoxApi`)
/// so AutoHotkey, Listary, and PowerShell scripts can send JSON commands directly.
#[cfg(windows)]
pub fn start_wm_copydata_listener(
    tx: futures::channel::mpsc::UnboundedSender<(String, std::sync::mpsc::SyncSender<String>)>,
) {
    use std::sync::OnceLock;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG,
        RegisterClassW, TranslateMessage, WM_COPYDATA, WNDCLASSW,
    };
    use windows::core::w;

    static API_TX: OnceLock<
        futures::channel::mpsc::UnboundedSender<(String, std::sync::mpsc::SyncSender<String>)>,
    > = OnceLock::new();
    let _ = API_TX.set(tx);

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_COPYDATA {
            if lparam.0 == 0 {
                return LRESULT(0);
            }
            let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
            if cds.dwData == WM_COPYDATA_MAGIC
                && !cds.lpData.is_null()
                && cds.cbData > 0
                && (cds.cbData as usize) <= MAX_REQUEST_BYTES
            {
                let bytes = unsafe {
                    std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)
                };
                if let Ok(json) = std::str::from_utf8(bytes)
                    && let Some(tx) = API_TX.get()
                {
                    let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
                    if tx.unbounded_send((json.to_string(), reply_tx)).is_ok() {
                        let ok = reply_rx
                            .recv_timeout(std::time::Duration::from_secs(2))
                            .ok()
                            .and_then(|r| serde_json::from_str::<ApiResponse>(&r).ok())
                            .is_some_and(|r| r.ok);
                        return LRESULT(if ok { 1 } else { 0 });
                    }
                }
            }
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    let _ = std::thread::Builder::new().name("folderfox-wm-api".into()).spawn(move || unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("FolderFoxJsonApiWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            Default::default(),
            class_name,
            w!("FolderFoxApi"),
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst.into()),
            None,
        );
        if hwnd.is_err() {
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_validates_version_and_fields() {
        let req = parse_request(r#"{"v":1,"cmd":"open","path":"D:\\Work","new_tab":true,"select":["a.txt"]}"#).unwrap();
        assert_eq!(req.cmd, "open");
        assert_eq!(req.path.as_deref(), Some("D:\\Work"));
        assert!(req.new_tab);
        assert_eq!(req.select, vec!["a.txt"]);

        let bad_v = parse_request(r#"{"v":2,"cmd":"state"}"#).unwrap_err();
        assert!(!bad_v.ok);
        assert!(bad_v.error.unwrap().contains("version"));

        let bad_json = parse_request("not-json").unwrap_err();
        assert!(!bad_json.ok);
    }

    #[test]
    fn destructive_commands_are_blocked() {
        assert!(!is_safe_command("DeleteToTrash"));
        assert!(!is_safe_command("DeletePermanently"));
        assert!(!is_safe_command("PasteFiles"));
        assert!(!is_safe_command("CutFiles"));
        assert!(!is_safe_command("MoveToOther"));
        assert!(!is_safe_command("CopyOrRefresh"));
        assert!(!is_safe_command("OpenTerminal"));
        assert!(!is_safe_command("BatchRenameOpen"));
        assert!(!is_safe_command("OpenOrganizer"));
        assert!(!is_safe_command("NonExistentCommand"));
        assert!(is_safe_command("ToggleHidden"));
    }

    #[test]
    fn only_allowlisted_commands_pass() {
        for id in ["Open", "OpenGitPanel", "OpenLocalSend", "OpenCloudManager", "ContextMenu", "OpenSettings", "CreateTestData"] {
            assert!(!is_safe_command(id), "{id}");
        }
        for id in ["GoUp", "NewTab", "SelectAll", "ToggleHidden"] {
            assert!(is_safe_command(id), "{id}");
        }
        // every allowlisted id must exist in the keymap (catches renames)
        for id in ALLOWED_COMMANDS {
            assert!(crate::keymap::actions().iter().any(|c| c.id == *id), "{id}");
        }
    }

    #[test]
    fn open_path_rejects_unc_uri_and_device() {
        for bad in [
            r"\\server\share\x",
            "//server/share",
            r"\\?\C:\x",
            r"\\.\PHYSICALDRIVE0",
            "http://evil/x",
            "file:///C:/x",
            "relative/path",
            "",
        ] {
            assert!(!is_plain_local_path(bad), "{bad}");
        }
        assert!(is_plain_local_path(r"C:\Users\a"));
        assert!(is_plain_local_path("D:/Work"));
        #[cfg(not(windows))]
        assert!(is_plain_local_path("/home/a"));
    }

    #[test]
    fn parse_rejects_oversize_and_nul_inputs() {
        let huge = format!(r#"{{"v":1,"cmd":"open","path":"{}"}}"#, "a".repeat(MAX_REQUEST_BYTES + 1));
        assert!(!parse_request(&huge).unwrap_err().ok);

        let nul_path = r#"{"v":1,"cmd":"open","path":"C:\\tmp\\evil\u0000.txt"}"#;
        assert!(!parse_request(nul_path).unwrap_err().ok);

        let too_many = serde_json::json!({
            "v": 1,
            "cmd": "open",
            "path": "C:\\tmp",
            "select": vec!["a.txt"; MAX_SELECT_ITEMS + 1]
        })
        .to_string();
        assert!(!parse_request(&too_many).unwrap_err().ok);
    }
}
