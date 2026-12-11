//! Video and audio playback in the preview through libmpv, loaded at run time (the
//! user installs mpv: libmpv-2.dll on Windows, libmpv.so.2 on Linux). Frames
//! come from mpv's software renderer as BGRA and are drawn by GPUI like any
//! picture; mpv plays the sound itself.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

type Handle = *mut c_void;

#[repr(C)]
struct RenderParam {
    kind: c_int,
    data: *mut c_void,
}

// mpv/render.h
const PARAM_INVALID: c_int = 0;
const PARAM_API_TYPE: c_int = 1;
const PARAM_SW_SIZE: c_int = 17;
const PARAM_SW_FORMAT: c_int = 18;
const PARAM_SW_STRIDE: c_int = 19;
const PARAM_SW_POINTER: c_int = 20;
const UPDATE_FRAME: u64 = 1;
// mpv/client.h
const FORMAT_FLAG: c_int = 3;
const FORMAT_DOUBLE: c_int = 5;
const EVENT_NONE: c_int = 0;
const EVENT_END_FILE: c_int = 7;
/// `mpv_end_file_reason`: the file could not be played.
const END_ERROR: c_int = 4;

#[repr(C)]
struct EndFile {
    reason: c_int,
    error: c_int,
}

#[repr(C)]
struct Event {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

/// The libmpv functions used here.
struct Api {
    _lib: libloading::Library,
    create: unsafe extern "C" fn() -> Handle,
    initialize: unsafe extern "C" fn(Handle) -> c_int,
    set_option_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    command: unsafe extern "C" fn(Handle, *mut *const c_char) -> c_int,
    get_property: unsafe extern "C" fn(Handle, *const c_char, c_int, *mut c_void) -> c_int,
    set_property: unsafe extern "C" fn(Handle, *const c_char, c_int, *mut c_void) -> c_int,
    wait_event: unsafe extern "C" fn(Handle, f64) -> *mut Event,
    terminate_destroy: unsafe extern "C" fn(Handle),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    render_create: unsafe extern "C" fn(*mut Handle, Handle, *mut RenderParam) -> c_int,
    render_set_update_callback: unsafe extern "C" fn(Handle, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void),
    render_update: unsafe extern "C" fn(Handle) -> u64,
    render_render: unsafe extern "C" fn(Handle, *mut RenderParam) -> c_int,
    render_free: unsafe extern "C" fn(Handle),
}

/// Where libmpv is looked for, in order.
fn candidates() -> Vec<PathBuf> {
    let mut names: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        let files = ["libmpv-2.dll", "mpv-2.dll", "mpv-1.dll"];
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
            dirs.push(dir);
        }
        for var in ["ProgramFiles", "ProgramW6432"] {
            if let Some(p) = std::env::var_os(var) {
                dirs.push(PathBuf::from(p).join("mpv"));
            }
        }
        if let Some(p) = dirs::data_local_dir() {
            dirs.push(p.join("Programs").join("mpv"));
            dirs.push(p.join("mpv"));
        }
        if let Some(home) = dirs::home_dir() {
            dirs.push(home.join("scoop").join("apps").join("mpv").join("current"));
        }
        for (i, dir) in dirs.into_iter().enumerate() {
            names.extend(files.iter().map(|f| dir.join(f)));
            if i == 0 {
                // The one downloaded here is checked, so it goes before
                // whatever lies in other folders.
                names.extend(crate::deps::path(files[0]));
            }
        }
        // Then the folders of PATH, by full path: a bare name would also
        // be looked for in the current folder.
        if let Some(path) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path).filter(|d| d.is_absolute()) {
                names.extend(files.iter().map(|f| dir.join(f)));
            }
        }
    } else {
        names.extend(["libmpv.so.2", "libmpv.so.1", "libmpv.so"].iter().map(PathBuf::from));
    }
    names
}

static API: OnceLock<Api> = OnceLock::new();
/// Looked for and not found; asked on every redraw.
static MISSING: AtomicBool = AtomicBool::new(false);

/// A library was downloaded: the next question looks for it. One already
/// loaded stays until the program ends.
pub fn look_again() {
    MISSING.store(false, Ordering::Relaxed);
}

fn api() -> Option<&'static Api> {
    if let Some(api) = API.get() {
        return Some(api);
    }
    if MISSING.load(Ordering::Relaxed) {
        return None;
    }
    let found = candidates().into_iter().find_map(|name| unsafe {
            let lib = libloading::Library::new(&name).ok()?;
            macro_rules! sym {
                ($name:literal) => {
                    *lib.get(concat!($name, "\0").as_bytes()).ok()?
                };
            }
            Some(Api {
                create: sym!("mpv_create"),
                initialize: sym!("mpv_initialize"),
                set_option_string: sym!("mpv_set_option_string"),
                command: sym!("mpv_command"),
                get_property: sym!("mpv_get_property"),
                set_property: sym!("mpv_set_property"),
                wait_event: sym!("mpv_wait_event"),
                terminate_destroy: sym!("mpv_terminate_destroy"),
                error_string: sym!("mpv_error_string"),
                render_create: sym!("mpv_render_context_create"),
                render_set_update_callback: sym!("mpv_render_context_set_update_callback"),
                render_update: sym!("mpv_render_context_update"),
                render_render: sym!("mpv_render_context_render"),
                render_free: sym!("mpv_render_context_free"),
                _lib: lib,
            })
        });
    match found {
        Some(api) => Some(API.get_or_init(|| api)),
        None => {
            MISSING.store(true, Ordering::Relaxed);
            None
        }
    }
}

/// Whether libmpv was found.
pub fn available() -> bool {
    api().is_some()
}

/// What the controls show.
#[derive(Clone, Copy, Default, Debug)]
pub struct State {
    pub pos: f64,
    pub duration: f64,
    pub paused: bool,
    pub volume: f64,
    pub muted: bool,
    /// Picture size as shown (rotation and pixel shape applied); 0 until known.
    pub video: (u32, u32),
}

enum Cmd {
    TogglePause,
    Seek(f64),
    Volume(f64),
    ToggleMute,
}

struct Shared {
    commands: Mutex<VecDeque<Cmd>>,
    /// Size wanted for frames (the box on screen, in device pixels).
    size: Mutex<(u32, u32)>,
    /// The newest frame: width, height, BGRA (opaque).
    frame: Mutex<Option<(u32, u32, Vec<u8>)>>,
    frames: AtomicU64,
    state: Mutex<State>,
    error: Mutex<Option<String>>,
    redraw: AtomicBool,
    /// The size changed: draw again even if mpv has no new frame (paused).
    resized: AtomicBool,
    stop: AtomicBool,
    wake: Condvar,
    wake_lock: Mutex<()>,
}

impl Shared {
    fn poke(&self) {
        let _guard = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.wake.notify_one();
    }
}

/// A video playing (paused at the start) on a thread of its own; stops when
/// dropped.
pub struct Player {
    shared: Arc<Shared>,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.poke();
    }
}

impl Player {
    /// Opens `path`; without `video` only the sound plays (no frames).
    pub fn open(path: &Path, volume: f64, video: bool) -> Result<Player, String> {
        let api = api().ok_or_else(|| crate::i18n::tr("Нужен mpv (libmpv) — см. Настройки → Программы").to_string())?;
        let shared = Arc::new(Shared {
            commands: Mutex::new(VecDeque::new()),
            size: Mutex::new((640, 360)),
            frame: Mutex::new(None),
            frames: AtomicU64::new(0),
            state: Mutex::new(State { paused: true, volume, ..Default::default() }),
            error: Mutex::new(None),
            redraw: AtomicBool::new(true),
            resized: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            wake: Condvar::new(),
            wake_lock: Mutex::new(()),
        });
        #[cfg(unix)]
        let raw_bytes = {
            use std::os::unix::ffi::OsStrExt as _;
            path.as_os_str().as_bytes()
        };
        #[cfg(not(unix))]
        let raw_owned = path.to_string_lossy().into_owned();
        #[cfg(not(unix))]
        let raw_bytes = raw_owned.as_bytes();
        let file = CString::new(raw_bytes).map_err(|e| e.to_string())?;
        let thread_shared = shared.clone();
        std::thread::Builder::new()
            .name("folderfox-mpv".into())
            .spawn(move || {
                if let Err(e) = unsafe { run(api, &file, volume, video, &thread_shared) } {
                    *thread_shared.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                    thread_shared.frames.fetch_add(1, Ordering::Relaxed);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Player { shared })
    }

    /// Frame size wanted, in device pixels (kept within 1920 × 1080).
    pub fn set_size(&self, w: u32, h: u32) {
        let k = (1920. / w.max(1) as f32).min(1080. / h.max(1) as f32).min(1.);
        let size = (((w as f32 * k) as u32).max(16), ((h as f32 * k) as u32).max(16));
        let mut cur = self.shared.size.lock().unwrap_or_else(|e| e.into_inner());
        if *cur != size {
            *cur = size;
            self.shared.resized.store(true, Ordering::Relaxed);
            drop(cur);
            self.shared.poke();
        }
    }

    /// The frame counter: changes whenever a new frame (or an error) arrived.
    pub fn frames(&self) -> u64 {
        self.shared.frames.load(Ordering::Relaxed)
    }

    pub fn take_frame(&self) -> Option<(u32, u32, Vec<u8>)> {
        self.shared.frame.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn state(&self) -> State {
        *self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn send(&self, cmd: Cmd) {
        self.shared.commands.lock().unwrap_or_else(|e| e.into_inner()).push_back(cmd);
        self.shared.poke();
    }

    pub fn toggle_pause(&self) {
        self.send(Cmd::TogglePause);
    }

    /// Seconds from the start.
    pub fn seek(&self, secs: f64) {
        self.send(Cmd::Seek(secs));
    }

    pub fn set_volume(&self, volume: f64) {
        self.send(Cmd::Volume(volume.clamp(0., 100.)));
    }

    pub fn toggle_mute(&self) {
        self.send(Cmd::ToggleMute);
    }
}

unsafe extern "C" fn on_update(ctx: *mut c_void) {
    // `ctx` is the `Shared` kept alive by `run` until the callback is gone.
    let shared = unsafe { &*(ctx as *const Shared) };
    shared.redraw.store(true, Ordering::Relaxed);
    shared.poke();
}

struct MpvGuard<'a>(&'a Api, Handle);
impl Drop for MpvGuard<'_> {
    fn drop(&mut self) {
        if !self.1.is_null() {
            unsafe { (self.0.terminate_destroy)(self.1) };
        }
    }
}

struct RenderGuard<'a>(&'a Api, Handle);
impl Drop for RenderGuard<'_> {
    fn drop(&mut self) {
        if !self.1.is_null() {
            unsafe {
                (self.0.render_set_update_callback)(self.1, None, std::ptr::null_mut());
                (self.0.render_free)(self.1);
            }
        }
    }
}

unsafe fn run(api: &Api, file: &CStr, volume: f64, video: bool, shared: &Arc<Shared>) -> Result<(), String> {
    unsafe {
        // Opening is not free: a preview gone meanwhile stops here.
        if shared.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mpv_raw = (api.create)();
        if mpv_raw.is_null() {
            return Err("mpv_create".into());
        }
        let mpv_guard = MpvGuard(api, mpv_raw);
        let mpv = mpv_guard.1;
        let err = |code: c_int| CStr::from_ptr((api.error_string)(code)).to_string_lossy().into_owned();
        let opt = |k: &str, v: &str| {
            let (k, v) = (CString::new(k).unwrap(), CString::new(v).unwrap());
            (api.set_option_string)(mpv, k.as_ptr(), v.as_ptr());
        };
        // A plain player: no user config, scripts, OSD, keys or network.
        for (k, v) in [
            ("config", "no"),
            ("load-scripts", "no"),
            ("ytdl", "no"),
            ("osc", "no"),
            ("input-default-bindings", "no"),
            ("input-vo-keyboard", "no"),
            ("terminal", "no"),
            ("vo", if video { "libmpv" } else { "null" }),
            ("hwdec", "auto-copy-safe"),
            ("keep-open", "yes"),
            ("pause", "yes"),
            ("audio-display", "no"),
            ("sub-auto", "fuzzy"),
        ] {
            opt(k, v);
        }
        opt("volume", &format!("{}", volume.clamp(0., 100.)));
        if cfg!(test) {
            // Test machines may have no sound card.
            opt("ao", "null");
        }
        if !video {
            // Music: no picture track (the preview shows the cover itself).
            opt("vid", "no");
        }
        let code = (api.initialize)(mpv);
        if code < 0 {
            return Err(err(code));
        }
        if shared.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut render_raw: Handle = std::ptr::null_mut();
        if video {
            let mut api_type = *b"sw\0";
            let mut params = [
                RenderParam { kind: PARAM_API_TYPE, data: api_type.as_mut_ptr() as *mut c_void },
                RenderParam { kind: PARAM_INVALID, data: std::ptr::null_mut() },
            ];
            let code = (api.render_create)(&mut render_raw, mpv, params.as_mut_ptr());
            if code < 0 {
                return Err(err(code));
            }
        }
        let render_guard = RenderGuard(api, render_raw);
        let render = render_guard.1;
        if !render.is_null() {
            (api.render_set_update_callback)(render, Some(on_update), Arc::as_ptr(shared) as *mut c_void);
        }

        let loadfile = CString::new("loadfile").unwrap();
        let mut args = [loadfile.as_ptr(), file.as_ptr(), std::ptr::null()];
        let code = (api.command)(mpv, args.as_mut_ptr());
        if code < 0 {
            return Err(err(code));
        }

        let prop = |name: &str| CString::new(name).unwrap();
        let (p_pause, p_pos, p_dur, p_vol, p_mute) =
            (prop("pause"), prop("time-pos"), prop("duration"), prop("volume"), prop("mute"));
        let p_eof = prop("eof-reached");
        let (p_dw, p_dh) = (prop("dwidth"), prop("dheight"));
        let get_f = |p: &CString| {
            let mut v = 0f64;
            ((api.get_property)(mpv, p.as_ptr(), FORMAT_DOUBLE, &mut v as *mut f64 as *mut c_void) >= 0).then_some(v)
        };
        let get_b = |p: &CString| {
            let mut v: c_int = 0;
            ((api.get_property)(mpv, p.as_ptr(), FORMAT_FLAG, &mut v as *mut c_int as *mut c_void) >= 0).then_some(v != 0)
        };
        let set_f = |p: &CString, mut v: f64| {
            (api.set_property)(mpv, p.as_ptr(), FORMAT_DOUBLE, &mut v as *mut f64 as *mut c_void);
        };
        let set_b = |p: &CString, v: bool| {
            let mut v: c_int = v as c_int;
            (api.set_property)(mpv, p.as_ptr(), FORMAT_FLAG, &mut v as *mut c_int as *mut c_void);
        };

        let mut buf: Vec<u8> = Vec::new();
        while !shared.stop.load(Ordering::Relaxed) {
            let commands: Vec<Cmd> = shared.commands.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
            for cmd in commands {
                match cmd {
                    Cmd::TogglePause => {
                        let paused = get_b(&p_pause).unwrap_or(true);
                        // keep-open holds the last frame at the end: Play
                        // starts over from the beginning.
                        if paused && get_b(&p_eof).unwrap_or(false) {
                            let seek = CString::new("seek").unwrap();
                            let to = CString::new("0").unwrap();
                            let how = CString::new("absolute").unwrap();
                            let mut args = [seek.as_ptr(), to.as_ptr(), how.as_ptr(), std::ptr::null()];
                            (api.command)(mpv, args.as_mut_ptr());
                        }
                        set_b(&p_pause, !paused)
                    }
                    Cmd::Seek(secs) => {
                        let seek = CString::new("seek").unwrap();
                        let to = CString::new(format!("{:.3}", secs.max(0.))).unwrap();
                        let how = CString::new("absolute").unwrap();
                        let mut args = [seek.as_ptr(), to.as_ptr(), how.as_ptr(), std::ptr::null()];
                        (api.command)(mpv, args.as_mut_ptr());
                    }
                    Cmd::Volume(v) => set_f(&p_vol, v),
                    Cmd::ToggleMute => set_b(&p_mute, !get_b(&p_mute).unwrap_or(false)),
                }
            }
            // The event queue must be drained or mpv complains it is full.
            loop {
                let ev = (api.wait_event)(mpv, 0.);
                if ev.is_null() || (*ev).event_id == EVENT_NONE {
                    break;
                }
                // A file mpv cannot play ends at once with an error.
                if (*ev).event_id == EVENT_END_FILE && !(*ev).data.is_null() {
                    let end = &*((*ev).data as *const EndFile);
                    if end.reason == END_ERROR {
                        *shared.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(err(end.error));
                        shared.frames.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            let new_frame = !render.is_null()
                && shared.redraw.swap(false, Ordering::Relaxed)
                && (api.render_update)(render) & UPDATE_FRAME != 0;
            let resized = shared.resized.swap(false, Ordering::Relaxed);
            if video && !render.is_null() && (new_frame || resized) {
                let (w, h) = *shared.size.lock().unwrap_or_else(|e| e.into_inner());
                // Rows aligned to 64 bytes, as mpv's SIMD code prefers.
                let stride = (w as usize * 4).div_ceil(64) * 64;
                buf.resize(stride * h as usize + 64, 0);
                let offset = buf.as_ptr().align_offset(64);
                let mut size: [c_int; 2] = [w as c_int, h as c_int];
                let mut format = *b"bgr0\0";
                let mut stride_v: usize = stride;
                let mut params = [
                    RenderParam { kind: PARAM_SW_SIZE, data: size.as_mut_ptr() as *mut c_void },
                    RenderParam { kind: PARAM_SW_FORMAT, data: format.as_mut_ptr() as *mut c_void },
                    RenderParam { kind: PARAM_SW_STRIDE, data: &mut stride_v as *mut usize as *mut c_void },
                    RenderParam { kind: PARAM_SW_POINTER, data: buf.as_mut_ptr().add(offset) as *mut c_void },
                    RenderParam { kind: PARAM_INVALID, data: std::ptr::null_mut() },
                ];
                if (api.render_render)(render, params.as_mut_ptr()) >= 0 {
                    let mut px = Vec::with_capacity(w as usize * h as usize * 4);
                    for row in 0..h as usize {
                        let start = offset + row * stride;
                        px.extend_from_slice(&buf[start..start + w as usize * 4]);
                    }
                    for p in px.as_chunks_mut::<4>().0 {
                        p[3] = 255;
                    }
                    *shared.frame.lock().unwrap_or_else(|e| e.into_inner()) = Some((w, h, px));
                    shared.frames.fetch_add(1, Ordering::Relaxed);
                }
            }
            {
                let mut s = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                s.paused = get_b(&p_pause).unwrap_or(s.paused);
                s.pos = get_f(&p_pos).unwrap_or(s.pos);
                s.duration = get_f(&p_dur).unwrap_or(s.duration);
                s.volume = get_f(&p_vol).unwrap_or(s.volume);
                s.muted = get_b(&p_mute).unwrap_or(s.muted);
                if video && let (Some(w), Some(h)) = (get_f(&p_dw), get_f(&p_dh)) {
                    s.video = (w as u32, h as u32);
                }
            }
            let guard = shared.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
            if !shared.redraw.load(Ordering::Relaxed)
                && !shared.resized.load(Ordering::Relaxed)
                && shared.commands.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
                && !shared.stop.load(Ordering::Relaxed)
            {
                let _ = shared.wake.wait_timeout(guard, Duration::from_millis(100));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays a generated clip when both libmpv and ffmpeg are installed.
    #[test]
    fn play_after_the_end_starts_over() {
        if !available() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("folderfox-mpv-end-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("clip.mp4");
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=blue:s=64x48:d=1", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status();
        if !made.is_ok_and(|s| s.success()) {
            return;
        }
        let player = Player::open(&clip, 0., true).unwrap();
        player.set_size(64, 48);
        player.toggle_pause();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        // Wait for the end: keep-open pauses on the last frame.
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let s = player.state();
            if s.paused && s.duration > 0.5 && s.pos > s.duration - 0.2 {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "never ended: {s:?}");
        }
        player.toggle_pause();
        std::thread::sleep(Duration::from_millis(300));
        let s = player.state();
        assert!(!s.paused && s.pos < 0.6, "{s:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plays_a_clip() {
        if !available() {
            eprintln!("libmpv not found: skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("folderfox-mpv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("clip.mp4");
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=red:s=320x240:d=2", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status();
        if !made.is_ok_and(|s| s.success()) {
            eprintln!("ffmpeg not found: skipped");
            return;
        }
        let player = Player::open(&clip, 0., true).unwrap();
        player.set_size(160, 120);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        // A black frame may come first (drawn for the new size before the
        // video is decoded): wait for the picture.
        let frame = loop {
            if let Some(f) = player.take_frame()
                && f.2[((f.1 / 2 * f.0 + f.0 / 2) * 4) as usize + 2] > 200
            {
                break f;
            }
            assert!(player.error().is_none(), "{:?}", player.error());
            assert!(std::time::Instant::now() < deadline, "no frame");
            std::thread::sleep(Duration::from_millis(20));
        };
        let (w, h, px) = frame;
        assert_eq!((w, h), (160, 120));
        // BGRA: the middle pixel is red.
        let mid = ((h / 2 * w + w / 2) * 4) as usize;
        assert!(px[mid + 2] > 200 && px[mid] < 60 && px[mid + 3] == 255, "{:?}", &px[mid..mid + 4]);
        player.toggle_pause();
        std::thread::sleep(Duration::from_millis(600));
        let s = player.state();
        assert!(!s.paused && s.duration > 1.5, "{s:?}");
        player.seek(1.0);
        std::thread::sleep(Duration::from_millis(300));
        assert!(player.state().pos >= 0.9, "{:?}", player.state());
        drop(player);
        // Music: sound only, time runs, no frames.
        let song = dir.join("tone.mp3");
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=3"])
            .arg(&song)
            .status();
        if made.is_ok_and(|s| s.success()) {
            let player = Player::open(&song, 0., false).unwrap();
            player.set_size(160, 120);
            std::thread::sleep(Duration::from_millis(500));
            player.toggle_pause();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while player.state().pos < 0.3 {
                assert!(player.error().is_none(), "{:?}", player.error());
                assert!(std::time::Instant::now() < deadline, "music does not play: {:?}", player.state());
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(player.state().duration > 2.5, "{:?}", player.state());
            assert!(player.take_frame().is_none());
        }
        // A file mpv cannot play reports an error instead of loading forever.
        let bad = dir.join("bad.mp4");
        std::fs::write(&bad, b"not a video at all").unwrap();
        let player = Player::open(&bad, 0., true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while player.error().is_none() {
            assert!(std::time::Instant::now() < deadline, "no error for a bad file");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_dir_all(dir).ok();
    }
}
