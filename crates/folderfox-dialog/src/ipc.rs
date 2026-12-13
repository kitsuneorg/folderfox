//! Named-pipe IPC inside the host application.
//!
//! Creates a unique named pipe, launches `folderfox.exe --pick-pipe <pipe_name>`
//! (discovered via `folderfox-exe.txt` stored next to this DLL), and pumps Win32
//! messages while waiting so the host window stays responsive and repaints cleanly.

use std::ffi::OsString;
use std::fs::File;
use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::IO::CancelSynchronousIo;
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};
use windows::core::PCWSTR;

use crate::proto::{DialogRequest, DialogResponse, read_frame, write_frame};

/// How long the picker process may take to connect to the pipe.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

static PIPE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Finds `folderfox.exe` from `folderfox-exe.txt` beside this DLL (or next to the DLL directly).
pub fn find_folderfox_exe() -> Option<PathBuf> {
    let mut hmod = HMODULE::default();
    let addr = find_folderfox_exe as *const () as *const u16;
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(addr),
            &mut hmod,
        )
        .ok()?;
    }
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetModuleFileNameW(Some(hmod), &mut buf) } as usize;
    if n == 0 {
        return None;
    }
    let dll_path = PathBuf::from(OsString::from_wide(&buf[..n]));
    let dir = dll_path.parent()?;
    if let Ok(txt) = std::fs::read_to_string(dir.join("folderfox-exe.txt")) {
        let p = PathBuf::from(txt.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let sibling = dir.join("folderfox.exe");
    sibling.is_file().then_some(sibling)
}

/// Asks `folderfox.exe` to show the picker dialog for `req`. Returns `None` if
/// `folderfox.exe` could not be launched or failed to connect (caller falls back
/// to Windows' real `comdlg32.dll` dialog).
pub fn ask_folderfox(req: DialogRequest) -> Option<DialogResponse> {
    let exe = find_folderfox_exe()?;
    let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pipe_name = format!(r"\\.\pipe\folderfox-dlg-{}-{seq}", std::process::id());
    let wide_pipe: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();

    let handle: HANDLE = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide_pipe.as_ptr()),
            // FIRST_PIPE_INSTANCE: fail instead of joining a pipe someone else pre-created.
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            64 * 1024,
            64 * 1024,
            5_000,
            None,
        )
    };
    if handle.is_invalid() {
        return None;
    }

    let mut child = match std::process::Command::new(&exe).arg("--pick-pipe").arg(&pipe_name).spawn() {
        Ok(c) => c,
        Err(_) => {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return None;
        }
    };
    let expected_pid = child.id();

    let raw_handle = handle.0 as isize;
    let (tx, rx) = mpsc::channel::<Option<DialogResponse>>();
    let connected = Arc::new(AtomicBool::new(false));
    let connected_t = connected.clone();

    let worker = std::thread::spawn(move || {
        let h = HANDLE(raw_handle as *mut _);
        let connected_ok = unsafe { ConnectNamedPipe(h, None) };
        if connected_ok.is_err() {
            let err = unsafe { windows::Win32::Foundation::GetLastError() };
            // ERROR_PIPE_CONNECTED (535) means the client connected before ConnectNamedPipe.
            if err.0 != 535 {
                unsafe {
                    let _ = CloseHandle(h);
                }
                let _ = tx.send(None);
                return;
            }
        }
        let mut client_pid = 0u32;
        if unsafe { GetNamedPipeClientProcessId(h, &mut client_pid) }.is_err() || client_pid != expected_pid {
            unsafe {
                let _ = DisconnectNamedPipe(h);
                let _ = CloseHandle(h);
            }
            let _ = tx.send(None);
            return;
        }
        connected_t.store(true, Ordering::SeqCst);
        let mut pipe = unsafe { File::from_raw_handle(h.0 as _) };
        let resp = write_frame(&mut pipe, &req)
            .ok()
            .and_then(|()| read_frame::<_, DialogResponse>(&mut pipe).ok());
        let _ = tx.send(resp);
    });

    // Pump host messages while the user interacts with FolderFox's picker window.
    let started = Instant::now();
    let result = loop {
        if let Ok(resp) = rx.try_recv() {
            break resp;
        }
        if let Ok(Some(_)) = child.try_wait() {
            // Child exited — give pipe thread a brief moment to deliver final frame.
            break rx.recv_timeout(Duration::from_millis(200)).ok().flatten();
        }
        if !connected.load(Ordering::SeqCst) && started.elapsed() > CONNECT_TIMEOUT {
            // The picker never connected: do not wait forever in ConnectNamedPipe.
            let _ = child.kill();
            break None;
        }
        if started.elapsed() > Duration::from_secs(3600) {
            let _ = child.kill();
            break None;
        }
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    // Make sure the pipe thread is not left blocked in ConnectNamedPipe / ReadFile.
    // The cancel can race with the thread entering the call, so repeat briefly.
    let thread_handle = HANDLE(worker.as_raw_handle());
    for _ in 0..40 {
        if worker.is_finished() {
            break;
        }
        unsafe {
            let _ = CancelSynchronousIo(thread_handle);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    result
}
