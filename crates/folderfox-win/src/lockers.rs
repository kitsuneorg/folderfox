//! Finds which processes hold a file or folder open using Windows Restart
//! Manager (`RmStartSession` / `RmGetList`, requires no admin privileges).

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
    RmStartSession,
};
use windows::core::{PCWSTR, PWSTR};

use crate::wide::wide;

const MAX_FILES: usize = 2000;
const MAX_DEPTH: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locker {
    pub pid: u32,
    pub name: String,
}

/// Returns all processes holding any of `paths` open. Blocking: call off UI thread.
pub fn who_holds(paths: &[PathBuf]) -> Result<Vec<Locker>, String> {
    let files = collect_files(paths);
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    let r = unsafe { RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())) };
    if r != ERROR_SUCCESS {
        return Err(format!("RmStartSession failed: {}", r.0));
    }
    let out = query_session(session, &files);
    unsafe {
        let _ = RmEndSession(session);
    }
    out
}

fn query_session(session: u32, files: &[PathBuf]) -> Result<Vec<Locker>, String> {
    let wides: Vec<Vec<u16>> = files.iter().map(wide).collect();
    let ptrs: Vec<PCWSTR> = wides.iter().map(|w| PCWSTR(w.as_ptr())).collect();
    for chunk in ptrs.chunks(256) {
        let r = unsafe { RmRegisterResources(session, Some(chunk), None, None) };
        if r != ERROR_SUCCESS {
            return Err(format!("RmRegisterResources failed: {}", r.0));
        }
    }
    let mut infos: Vec<RM_PROCESS_INFO> = Vec::new();
    for _ in 0..4 {
        let (mut needed, mut count, mut reasons) = (0u32, infos.len() as u32, 0u32);
        let ptr = if infos.is_empty() { None } else { Some(infos.as_mut_ptr()) };
        let r = unsafe { RmGetList(session, &mut needed, &mut count, ptr, &mut reasons) };
        if r == ERROR_SUCCESS {
            infos.truncate(count as usize);
            return Ok(parse_lockers(&infos));
        }
        if r != ERROR_MORE_DATA {
            return Err(format!("RmGetList failed: {}", r.0));
        }
        infos = vec![RM_PROCESS_INFO::default(); needed as usize + 4];
    }
    Err("Список блокирующих процессов постоянно меняется".into())
}

fn parse_lockers(infos: &[RM_PROCESS_INFO]) -> Vec<Locker> {
    let mut out: Vec<Locker> = Vec::new();
    for info in infos {
        let len = info.strAppName.iter().position(|&c| c == 0).unwrap_or(info.strAppName.len());
        let name = String::from_utf16_lossy(&info.strAppName[..len]);
        let pid = info.Process.dwProcessId;
        if !out.iter().any(|l| l.pid == pid) {
            out.push(Locker { pid, name });
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

fn collect_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            walk(p, 0, &mut out);
        } else {
            out.push(p.clone());
        }
        if out.len() >= MAX_FILES {
            out.truncate(MAX_FILES);
            break;
        }
    }
    out
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut sub = Vec::new();
    for e in rd.flatten() {
        if out.len() >= MAX_FILES {
            return;
        }
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            if !ft.is_symlink() {
                sub.push(e.path());
            }
        } else {
            out.push(e.path());
        }
    }
    if depth < MAX_DEPTH {
        for d in sub {
            walk(&d, depth + 1, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn reports_current_process_holding_open_file() {
        let path = std::env::temp_dir().join(format!("folderfox-lock-{}.txt", std::process::id()));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"held").unwrap();
        let lockers = who_holds(std::slice::from_ref(&path)).unwrap();
        assert!(lockers.iter().any(|l| l.pid == std::process::id()), "{lockers:?}");
        drop(f);
        let _ = std::fs::remove_file(&path);
    }
}
