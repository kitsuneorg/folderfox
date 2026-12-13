//! Windows side of the installer: registry, shortcuts, processes, elevation.
//! Compiled on Windows only (`stub.rs` stands in elsewhere).

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, ERROR_SUCCESS, HANDLE, HWND};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    IPersistFile,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories, SetDllDirectoryW};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
    WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_PublicDesktop, IShellLinkW, KF_FLAG_DEFAULT,
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHELLEXECUTEINFOW, SHGetKnownFolderPath,
    ShellExecuteExW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{Interface as _, PCWSTR, PWSTR, w};

use crate::engine::Platform;
use crate::options::Existing;
use crate::safety;
use crate::plan::{
    self, Hive, LinkFolder, MAIN_EXE, OPEN_IN_KEYS, Plan, RegData, RegWrite, SETUP_EXE, inno_key, uninstall_key,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// Narrows where later `LoadLibrary` calls look: System32 only, never the exe's folder (often
/// Downloads) or the current directory, so a planted DLL next to the installer is not loaded.
/// DLLs the loader maps before `main` (static imports) are not affected; they are the system ones.
/// The installer is a single exe, so nothing legitimate lives next to it.
pub fn harden() {
    unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
        let _ = SetDllDirectoryW(w!(""));
    }
}

/// `%SystemRoot%\System32`.
fn system_dir() -> PathBuf {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf[..])) } as usize;
    if n == 0 || n >= buf.len() {
        return PathBuf::from(r"C:\Windows\System32");
    }
    PathBuf::from(OsString::from_wide(&buf[..n]))
}

/// A system tool by full path (never found through PATH or the current directory).
fn system_exe(name: &str) -> PathBuf {
    system_dir().join(name)
}

pub fn ui_language() -> Option<u16> {
    Some(unsafe { GetUserDefaultUILanguage() })
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    // Exact Windows CommandLineToArgvW quoting: double N backslashes before `"`
    // (+ 1 to escape `"`) and double trailing N backslashes before closing `"`.
    let mut out = String::with_capacity(a.len() + 2);
    out.push('"');
    let mut bs = 0usize;
    for ch in a.chars() {
        match ch {
            '\\' => bs += 1,
            '"' => {
                for _ in 0..(bs * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                bs = 0;
            }
            _ => {
                for _ in 0..bs {
                    out.push('\\');
                }
                bs = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(bs * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Runs this exe elevated (UAC prompt) with `args`, waits and returns its exit code.
pub fn elevated_run(args: &[String]) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let file = wide(&exe.to_string_lossy());
    let params = wide(&args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" "));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: HWND::default(),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            return Err(if e.code() == ERROR_CANCELLED.to_hresult() {
                "administrator rights were declined (the UAC prompt was cancelled)".to_string()
            } else {
                format!("could not start the administrator step: {}", e.message())
            });
        }
        if info.hProcess.is_invalid() {
            return Err("the elevated process did not start".into());
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let ok = GetExitCodeProcess(info.hProcess, &mut code).is_ok();
        let _ = CloseHandle(info.hProcess);
        if ok { Ok(code) } else { Err("no exit code from the elevated process".into()) }
    }
}

/// How long `--set-default` / `--restore-default` may take before they are killed.
const FOLDERFOX_CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// Runs `<dir>\folderfox.exe <arg>` hidden as the current (non-elevated) user and waits at most
/// 15 s. An empty `arg` starts FolderFox normally and does not wait. Nothing runs from an unsafe folder.
pub fn run_folderfox(dir: &str, arg: &str) {
    if safety::is_safe_install_dir(dir).is_err() {
        return;
    }
    let exe = Path::new(dir).join(MAIN_EXE);
    if !exe.is_file() {
        return;
    }
    let mut cmd = std::process::Command::new(exe);
    if arg.is_empty() {
        let _ = cmd.spawn();
        return;
    }
    let Ok(mut child) = cmd.arg(arg).creation_flags(CREATE_NO_WINDOW).spawn() else { return };
    let deadline = Instant::now() + FOLDERFOX_CALL_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            Ok(Some(_)) => break,
        }
    }
}

pub fn launch(dir: &str) {
    run_folderfox(dir, "");
}

pub fn settings_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("FolderFox"))
}

const TEMP_DIR_PREFIX: &str = "folderfox-uninstall-";

/// A new, empty, randomly named folder in %TEMP% (`create_dir` fails when the name exists, so a
/// pre-planted folder or link is never reused).
fn private_temp_dir() -> Result<PathBuf, String> {
    use std::hash::{BuildHasher as _, Hasher as _};
    let base = std::env::temp_dir();
    for i in 0..16u32 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        h.write_u32(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        let p = base.join(format!("{TEMP_DIR_PREFIX}{:016x}", h.finish()));
        match std::fs::create_dir(&p) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("could not create a temporary folder".into())
}

/// When running from the install folder, copies this exe into a fresh random folder in %TEMP% and
/// starts it with `args` (plus `--from-copy`), so the install folder, this exe included, can be
/// deleted. `Ok(true)` = started.
pub fn relaunch_uninstaller_from_copy(args: &[String]) -> Result<bool, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let Some(dir) = me.parent() else { return Ok(false) };
    if !dir.join(MAIN_EXE).is_file() || me.file_name().is_none_or(|n| !n.eq_ignore_ascii_case(SETUP_EXE)) {
        return Ok(false);
    }
    let tmp = private_temp_dir()?;
    let copy = tmp.join(SETUP_EXE);
    let mut full: Vec<String> = args.to_vec();
    if !full.iter().any(|a| a == "--dir" || a.starts_with("--dir=")) {
        full.extend(["--dir".to_string(), dir.to_string_lossy().into_owned()]);
    }
    full.push("--from-copy".into());
    let started = std::fs::copy(&me, &copy)
        .map_err(|e| e.to_string())
        .and_then(|_| std::process::Command::new(&copy).args(&full).spawn().map(|_| ()).map_err(|e| e.to_string()));
    if let Err(e) = started {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    Ok(true)
}

/// Queues `path` for deletion at the next reboot (best effort; needs admin rights to succeed).
fn delete_at_reboot(path: &Path) {
    let f = wide(&path.to_string_lossy());
    unsafe {
        let _ = MoveFileExW(PCWSTR(f.as_ptr()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
    }
}

/// Deletes this exe (and its private temp folder) after it exits: a detached `cmd` retries the
/// delete about once a second until the exe is no longer locked, then removes the folder. The
/// same two paths are also queued for deletion at the next reboot as a fallback.
pub fn schedule_self_delete() {
    let Ok(me) = std::env::current_exe() else { return };
    let dir = me
        .parent()
        .filter(|d| {
            d.file_name().is_some_and(|n| n.to_string_lossy().starts_with(TEMP_DIR_PREFIX))
                && d.parent().is_some_and(|p| p == std::env::temp_dir())
        })
        .map(Path::to_path_buf);
    delete_at_reboot(&me);
    if let Some(d) = &dir {
        delete_at_reboot(d);
    }
    let quote = |p: &Path| {
        let s = p.to_string_lossy().into_owned();
        // `"` would end the quoting, `%` and `!` would be expanded by cmd.
        (!s.contains(['"', '%', '!']) && !s.chars().any(char::is_control)).then(|| format!("\"{s}\""))
    };
    let Some(file) = quote(&me) else { return };
    let after = match dir.as_deref().map(quote) {
        Some(Some(d)) => format!("rmdir {d} >nul 2>&1 & exit"),
        Some(None) => return,
        None => "exit".to_string(),
    };
    let script = format!(
        "ping -n 3 127.0.0.1 >nul & for /l %i in (1,1,40) do @(del /f /q {file} >nul 2>&1 & \
         if not exist {file} ({after}) else (ping -n 2 127.0.0.1 >nul))"
    );
    let _ = std::process::Command::new(system_exe("cmd.exe"))
        .raw_arg(format!("/d /s /c \"{script}\""))
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

// ---- registry ----

fn root(hive: Hive) -> HKEY {
    match hive {
        Hive::CurrentUser => HKEY_CURRENT_USER,
        Hive::LocalMachine => HKEY_LOCAL_MACHINE,
    }
}

fn reg_write(hive: Hive, w: &RegWrite) -> Result<(), String> {
    let sub = wide(&w.key);
    let name = wide(&w.name);
    let mut hkey = HKEY::default();
    let st = unsafe {
        RegCreateKeyExW(
            root(hive),
            PCWSTR(sub.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if st != ERROR_SUCCESS {
        return Err(format!("registry {}: {st:?}", w.key));
    }
    let name_ptr = if w.name.is_empty() { PCWSTR::null() } else { PCWSTR(name.as_ptr()) };
    let res = unsafe {
        match &w.data {
            RegData::Str(s) => {
                let v = wide(s);
                let bytes = std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), v.len() * 2);
                RegSetValueExW(hkey, name_ptr, None, REG_SZ, Some(bytes))
            }
            RegData::Dword(d) => RegSetValueExW(hkey, name_ptr, None, REG_DWORD, Some(&d.to_le_bytes())),
        }
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if res != ERROR_SUCCESS {
        return Err(format!("registry {}: {res:?}", w.key));
    }
    Ok(())
}

fn reg_delete_tree(hive: Hive, key: &str) {
    let sub = wide(key);
    unsafe {
        let _ = RegDeleteTreeW(root(hive), PCWSTR(sub.as_ptr()));
    }
}

fn reg_key_exists(hive: Hive, key: &str) -> bool {
    let sub = wide(key);
    let mut h = HKEY::default();
    let st = unsafe { RegOpenKeyExW(root(hive), PCWSTR(sub.as_ptr()), None, KEY_READ, &mut h) };
    if st == ERROR_SUCCESS {
        unsafe {
            let _ = RegCloseKey(h);
        }
    }
    st == ERROR_SUCCESS
}

fn reg_get_str(hive: Hive, key: &str, name: &str) -> Option<String> {
    let sub = wide(key);
    let n = wide(name);
    let name_ptr = if name.is_empty() { PCWSTR::null() } else { PCWSTR(n.as_ptr()) };
    let mut bytes = 0u32;
    let st = unsafe {
        RegGetValueW(root(hive), PCWSTR(sub.as_ptr()), name_ptr, RRF_RT_REG_SZ, None, None, Some(&mut bytes))
    };
    if st != ERROR_SUCCESS || bytes < 2 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let mut got = (buf.len() * 2) as u32;
    let st = unsafe {
        RegGetValueW(
            root(hive),
            PCWSTR(sub.as_ptr()),
            name_ptr,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut got),
        )
    };
    if st != ERROR_SUCCESS {
        return None;
    }
    let chars = (got as usize / 2).min(buf.len());
    let len = buf[..chars].iter().position(|&c| c == 0).unwrap_or(chars);
    let s = OsString::from_wide(&buf[..len]).to_string_lossy().into_owned();
    (!s.is_empty()).then_some(s)
}

// ---- shortcuts ----

/// COM for the current thread; `CoUninitialize` only balances a successful `CoInitializeEx`
/// (S_OK or S_FALSE; a failure such as RPC_E_CHANGED_MODE must not be balanced).
struct Com {
    inited: bool,
}
impl Com {
    fn new() -> Com {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Com { inited: hr.is_ok() }
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.inited {
            unsafe { CoUninitialize() }
        }
    }
}

fn link_dir(folder: LinkFolder, all_users: bool) -> Option<PathBuf> {
    let id = match (folder, all_users) {
        (LinkFolder::Programs, false) => FOLDERID_Programs,
        (LinkFolder::Programs, true) => FOLDERID_CommonPrograms,
        (LinkFolder::Desktop, false) => FOLDERID_Desktop,
        (LinkFolder::Desktop, true) => FOLDERID_PublicDesktop,
    };
    unsafe {
        let p: PWSTR = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

fn create_link(path: &Path, target: &str, work_dir: &str) -> Result<(), String> {
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.message())?;
        let t = wide(target);
        let wd = wide(work_dir);
        let desc = wide("FolderFox");
        link.SetPath(PCWSTR(t.as_ptr())).map_err(|e| e.message())?;
        link.SetWorkingDirectory(PCWSTR(wd.as_ptr())).map_err(|e| e.message())?;
        link.SetDescription(PCWSTR(desc.as_ptr())).map_err(|e| e.message())?;
        link.SetIconLocation(PCWSTR(t.as_ptr()), 0).map_err(|e| e.message())?;
        let file: IPersistFile = link.cast().map_err(|e| e.message())?;
        let p = wide(&path.to_string_lossy());
        file.Save(PCWSTR(p.as_ptr()), true).map_err(|e| e.message())
    }
}

fn notify_shell() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

// ---- processes ----

/// Image paths and ids of running processes.
fn processes() -> Vec<(u32, PathBuf)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut pe = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut pe).is_ok();
        while more {
            if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pe.th32ProcessID) {
                let mut buf = [0u16; 1024];
                let mut len = buf.len() as u32;
                if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
                    out.push((pe.th32ProcessID, PathBuf::from(OsString::from_wide(&buf[..len as usize]))));
                }
                let _ = CloseHandle(h);
            }
            more = Process32NextW(snap, &mut pe).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// Running FolderFox processes of this folder: images exactly `<dir>\folderfox*.exe` (our three
/// names), never this process.
fn running_in(dir: &Path) -> Vec<u32> {
    let me = std::process::id();
    let d = dir.to_string_lossy();
    processes()
        .into_iter()
        .filter(|(pid, p)| *pid != me && safety::is_folderfox_image(&d, &p.to_string_lossy()))
        .map(|(pid, _)| pid)
        .collect()
}

fn close_in(dir: &Path) {
    if safety::is_safe_install_dir(&dir.to_string_lossy()).is_err() {
        return;
    }
    let pids = running_in(dir);
    if pids.is_empty() {
        return;
    }
    // Politely first (WM_CLOSE), then by force after a short wait.
    let taskkill = system_exe("taskkill.exe");
    for pid in &pids {
        let _ = std::process::Command::new(&taskkill)
            .args(["/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline && !running_in(dir).is_empty() {
        std::thread::sleep(Duration::from_millis(200));
    }
    for pid in running_in(dir) {
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                let _ = TerminateProcess(h, 1);
                let _ = CloseHandle(h);
            }
        }
    }
    std::thread::sleep(Duration::from_millis(300));
}

// ---- existing install ----

/// An install of ours or of the old Inno installer, from one hive only: HKCU for a per-user
/// install, HKLM for an all-users one (HKCU is writable by the user, so it never speaks for HKLM).
/// Entries pointing at an unsafe folder are ignored.
pub fn detect_existing_in(all_users: bool) -> Option<Existing> {
    let hive = plan::hive_of(all_users);
    for key in [uninstall_key(), inno_key()] {
        let Some(dir) = reg_get_str(hive, &key, "InstallLocation") else { continue };
        let dir = dir.trim_end_matches('\\').to_string();
        if safety::is_safe_install_dir(&dir).is_err() || !Path::new(&dir).join(MAIN_EXE).is_file() {
            continue;
        }
        let has_link = |f| link_dir(f, all_users).is_some_and(|d| d.join("FolderFox.lnk").is_file());
        return Some(Existing {
            version: reg_get_str(hive, &key, "DisplayVersion"),
            start_menu: has_link(LinkFolder::Programs),
            desktop: has_link(LinkFolder::Desktop),
            open_in: reg_key_exists(hive, OPEN_IN_KEYS[0].0),
            dir,
            all_users,
        });
    }
    None
}

/// An existing install: per-user first, then all-users.
pub fn detect_existing() -> Option<Existing> {
    detect_existing_in(false).or_else(|| detect_existing_in(true))
}

// ---- platform steps ----

/// What `apply_new` created or overwrote, to put back when a later step fails.
enum Undo {
    DeleteKey(Hive, String),
    RestoreStr(Hive, RegWrite),
    DeleteLink(PathBuf),
}

fn undo_all(list: Vec<Undo>) {
    for u in list.into_iter().rev() {
        match u {
            Undo::DeleteKey(hive, key) => reg_delete_tree(hive, &key),
            Undo::RestoreStr(hive, w) => {
                let _ = reg_write(hive, &w);
            }
            Undo::DeleteLink(p) => {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    notify_shell();
}

/// Writes the registry values and shortcuts of `plan`, recording how to undo each step.
fn apply_new(plan: &Plan, undo: &mut Vec<Undo>) -> Result<(), String> {
    let all = plan.hive == Hive::LocalMachine;
    let mut seen: Vec<&str> = Vec::new();
    for w in &plan.registry {
        let existed = if seen.contains(&w.key.as_str()) {
            true
        } else {
            seen.push(&w.key);
            let e = reg_key_exists(plan.hive, &w.key);
            if !e {
                undo.push(Undo::DeleteKey(plan.hive, w.key.clone()));
            }
            e
        };
        if existed && let Some(old) = reg_get_str(plan.hive, &w.key, &w.name) {
            undo.push(Undo::RestoreStr(plan.hive, RegWrite { key: w.key.clone(), name: w.name.clone(), data: RegData::Str(old) }));
        }
        reg_write(plan.hive, w)?;
    }
    for s in &plan.shortcuts {
        let Some(dir) = link_dir(s.folder, all) else { continue };
        let path = dir.join(&s.file_name);
        if !path.exists() {
            undo.push(Undo::DeleteLink(path.clone()));
        }
        create_link(&path, &s.target, &s.work_dir)?;
    }
    Ok(())
}

pub struct SysPlatform;

pub fn platform() -> SysPlatform {
    SysPlatform
}

impl Platform for SysPlatform {
    fn close_running(&self, dir: &Path) {
        close_in(dir);
    }

    fn apply(&self, plan: &Plan) -> Result<(), String> {
        let _com = Com::new();
        let mut undo = Vec::new();
        if let Err(e) = apply_new(plan, &mut undo) {
            undo_all(undo);
            return Err(e);
        }
        // Everything new is in place: only now drop what the new install replaces.
        let all = plan.hive == Hive::LocalMachine;
        // The old Inno entry is replaced by ours; its files were overwritten in place.
        reg_delete_tree(Hive::CurrentUser, &inno_key());
        reg_delete_tree(Hive::LocalMachine, &inno_key());
        if !plan.registry.iter().any(|w| w.key == OPEN_IN_KEYS[0].0) {
            for (key, _) in OPEN_IN_KEYS {
                reg_delete_tree(plan.hive, key);
            }
        }
        for folder in [LinkFolder::Programs, LinkFolder::Desktop] {
            if plan.shortcuts.iter().all(|s| s.folder != folder)
                && let Some(dir) = link_dir(folder, all)
            {
                let _ = std::fs::remove_file(dir.join("FolderFox.lnk"));
            }
        }
        notify_shell();
        Ok(())
    }

    fn remove(&self, all_users: bool, _dir: &str) -> Result<(), String> {
        let hive = plan::hive_of(all_users);
        let _com = Com::new();
        for folder in [LinkFolder::Programs, LinkFolder::Desktop] {
            if let Some(dir) = link_dir(folder, all_users) {
                let _ = std::fs::remove_file(dir.join("FolderFox.lnk"));
            }
        }
        for (key, _) in OPEN_IN_KEYS {
            reg_delete_tree(hive, key);
        }
        reg_delete_tree(hive, &uninstall_key());
        reg_delete_tree(hive, &inno_key());
        notify_shell();
        Ok(())
    }
}

/// Makes `--help` and argument errors visible when started from a console
/// (the exe has the GUI subsystem).
pub fn attach_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}
