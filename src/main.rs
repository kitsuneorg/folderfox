// Release builds are GUI apps without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

/// A Tracy zone for the rest of the enclosing block; nothing without `--features profile`.
#[allow(unused_macros)]
macro_rules! prof_scope {
    ($name:literal) => {
        #[cfg(feature = "profile")]
        profiling::scope!($name);
    };
}

mod about;
mod parent_columns;
mod recent_files;
mod semantic_ui;
mod signals;
#[cfg(test)]
mod test_support;
mod trash;
#[cfg(target_os = "linux")]
mod clipboard_serve;
mod api;
mod apps;
mod catalog_http;
mod cloud_ui;
mod cloud_vfs;
#[cfg(feature = "dev")]
mod collections_ui;
mod archive_dialog;
mod askpass;
mod columns;
mod commands;
mod folder_sizes;
mod convert_craft;
mod convert_photo_ui;
mod convert_ui;
mod compare_ui;
mod content_search;
mod file_compare_ui;
mod custom_actions_ui;
mod time_machine_ui;
mod defaultfm;
mod deps;
mod design;
mod connect;
#[cfg(feature = "dev")]
mod devdata;
mod devtools;
mod disk_tree;
mod disk_usage;
mod download_list;
mod downloads;
mod downloads_ui;
mod dragout;
mod dupes;
mod everything;
mod fs;
mod gesture;
mod git_data;
mod git_ui;
mod gitcmd;
mod glass;
mod gvfs;
mod hash;
mod history;
mod i18n;
mod icon_fd;
mod icon_store;
mod icon_theme;
mod icons;
mod index;
mod index_changes;
mod instance;
mod keymap;
mod lang_store;
mod likes_store;
#[cfg(target_os = "linux")]
mod linux_ext;
mod linux_vault;
mod localsend_ui;
mod location;
mod look;
mod menu;
mod mft_build;
mod new_file;
mod model3d;
mod motion;
mod nav_touch;
mod netcache;
mod ops;
mod organizer;
mod pane;
mod photo_codecs;
mod picker;
mod place_names;
#[cfg(target_os = "linux")]
mod portal;
mod palette;
mod perf;
mod plugin_updates;
mod plugins;
mod plugins_ui;
mod programs_ui;
mod portable_props;
mod prop_chooser;
mod props;
mod player;
mod prevhandler;
mod preview;
mod preview_client;
mod report;
mod rotate;
mod session;
mod settings;
mod settings_file;
mod shelf;
mod sysaccent;
mod wsl;
mod workspace_tools;
mod convert;
mod convert_radial_ui;
mod disk_cleanup;
mod file_progress;
mod speedtest;
mod tags;
mod theme_store;
mod themes;
mod tree;
mod ui;
mod ui_stall;
mod updater;
mod updater_ui;
mod util;
mod wallpaper;
#[cfg(windows)]
mod winutil;
mod shellmenu;
mod sshconfig;
mod sshfs;
mod viewers;
mod workspace;

use gpui_kit::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

fn main() {
    // Headless file conversion: `folderfox convert --to <ext> [--out <dir>] <files...>`.
    if std::env::args_os().nth(1).is_some_and(|a| a == "convert" || a == "--convert") {
        std::process::exit(convert::run_cli(std::env::args_os().skip(2)));
    }
    // One-shot elevated index build from the NTFS MFT: exit before GPUI starts.
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == "--mft-build") {
        mft_build::run(args.next().map(std::path::PathBuf::from));
        return;
    }
    // Isolated Windows shell context menu helper (IContextMenu in a child process).
    #[cfg(windows)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--shell-menu")) {
        std::process::exit(shellmenu::run_helper());
    }
    // Linux clipboard owner serving several MIME types (spawned by ops::clipboard_set).
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--clipboard-serve")) {
        std::process::exit(clipboard_serve::run());
    }
    // Git or ssh asks for a password: show the question, print the answer, exit.
    if let Some(question) = askpass::question() {
        std::process::exit(askpass::run(question));
    }
    photo_codecs::register();
    settings_file::wait_for_old();
    report::install_hook();
    updater::startup_guard();
    #[cfg(windows)]
    folderfox_win::ownfolder::leave();
    #[cfg(feature = "dhat-heap")]
    let _heap_profiler = dhat::Profiler::new_heap();
    // Generates the sandbox and makes it the start folder.
    #[cfg(feature = "dev")]
    devdata::handle_cli();
    // DirectLook isolated preview process (`folderfox --look <path> [--at <x>,<y>]`).
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() == Some(std::ffi::OsStr::new("--look"))
            && let Some(target) = args.next()
        {
            let mut hint_at = None;
            while let Some(flag) = args.next() {
                if flag == "--at"
                    && let Some(val) = args.next()
                    && let Some((xs, ys)) = val.to_string_lossy().split_once(',')
                    && let (Ok(x), Ok(y)) = (xs.parse::<f32>(), ys.parse::<f32>())
                {
                    hint_at = Some((x, y));
                }
            }
            std::process::exit(look::run(std::path::PathBuf::from(target), hint_at));
        }
    }
    // Linux: file-chooser portal backend and its picker window.
    #[cfg(target_os = "linux")]
    {
        let mut args = std::env::args_os().skip(1);
        match args.next().as_deref().and_then(|a| a.to_str()) {
            Some("--portal") => std::process::exit(portal::run()),
            Some("--pick") => std::process::exit(picker::run(&picker::read_request_line())),
            _ => {}
        }
    }
    // Windows special invocation modes: Open/Save dialog IPC, Photos neighbour helper, background tray.
    #[cfg(windows)]
    {
        let mut args = std::env::args_os().skip(1);
        match args.next().as_deref().and_then(|a| a.to_str()) {
            Some("--open-with-folder") => std::process::exit(folderfox_win::neighbours::helper_main()),
            Some("--pick-pipe") => {
                let pipe = args.next().unwrap_or_default();
                std::process::exit(picker::run_windows_pipe(&pipe.to_string_lossy()));
            }
            _ => {}
        }
    }
    // Unified local JSON API CLI (`folderfox --api '{"v":1,"cmd":"state"}'` or `folderfox --api -`).
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref().and_then(|a| a.to_str()) == Some("--api") {
            let payload = args.next().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "-".into());
            std::process::exit(api::run_cli(&payload));
        }
    }
    let start_hidden = std::env::args_os().any(|a| a.to_str() == Some("--no-window"));
    // Used by the Windows installer: make / stop being the default file manager.
    match std::env::args_os().nth(1).as_deref().and_then(|a| a.to_str()) {
        Some("--set-default") => std::process::exit(exit_code(defaultfm::set())),
        Some("--restore-default") if defaultfm::is_default() => std::process::exit(exit_code(defaultfm::restore())),
        Some("--restore-default") => std::process::exit(0),
        _ => {}
    }
    // A second launch hands its folders to the running window and exits.
    let (requests, api_rx) = match instance::acquire() {
        instance::Role::Handed => {
            updater::withdraw_startup_attempt();
            std::process::exit(0)
        }
        instance::Role::Primary(rx, api_rx, api_tx) => {
            #[cfg(windows)]
            api::start_wm_copydata_listener(api_tx);
            #[cfg(not(windows))]
            let _ = api_tx;
            // Only here: no other window is running that could write its old
            // settings over the imported ones.
            settings_file::apply_staged();
            (Some(rx), Some(api_rx))
        }
        instance::Role::Alone => (None, None),
    };
    #[cfg(windows)]
    {
        if let Ok(exe) = std::env::current_exe() {
            std::thread::spawn(move || folderfox_win::dialog_reg::heal_on_startup(&exe));
        }
        folderfox_win::removal::set_on_arrival(|drive| {
            index::watch_drive(drive);
        });
        folderfox_win::removal::start(|drive, done| {
            // Release live directory watches on the ejected drive and trim cached buffers.
            let released = index::unwatch_drive(drive);
            index::release_memory();
            let _ = done.send(released);
        });
    }
    #[cfg(target_os = "linux")]
    install_sigterm_handler();
    run_app(move |cx: &mut App| {
        if !start_hidden {
            workspace::open_main_window(cx);
        }
        // A day-old own index is rebuilt in the background.
        index::refresh_if_stale();

        #[cfg(windows)]
        let tray_rx: Option<futures::channel::mpsc::UnboundedReceiver<folderfox_win::tray::TrayEvent>> = {
            let (tx, rx) = futures::channel::mpsc::unbounded();
            if settings::General::get(cx).keep_in_tray || start_hidden {
                folderfox_win::tray::start(
                    move |ev| {
                        let _ = tx.unbounded_send(ev);
                    },
                    |shown| TRAY_STARTED.store(shown, Ordering::Release),
                );
                Some(rx)
            } else {
                None
            }
        };
        #[cfg(windows)]
        if let Some(mut rx) = tray_rx {
            use futures::StreamExt as _;
            cx.spawn(async move |cx| {
                while let Some(ev) = rx.next().await {
                    match ev {
                        folderfox_win::tray::TrayEvent::OpenWindow => cx.update(open_from_tray),
                        folderfox_win::tray::TrayEvent::QuitApp => {
                            if cx.update(|cx| quit_from_tray(folderfox_win::tray::stop, cx)) {
                                break;
                            }
                        }
                    }
                }
            })
            .detach();
        }

        #[cfg(target_os = "linux")]
        let linux_tray_rx: Option<futures::channel::mpsc::UnboundedReceiver<linux_ext::TrayEvent>> = {
            let (tx, rx) = futures::channel::mpsc::unbounded();
            if settings::General::get(cx).keep_in_tray || start_hidden {
                linux_ext::start_tray(
                    move |ev| {
                        let _ = tx.unbounded_send(ev);
                    },
                    || TRAY_STARTED.store(true, Ordering::Release),
                );
                Some(rx)
            } else {
                None
            }
        };
        #[cfg(target_os = "linux")]
        if let Some(mut rx) = linux_tray_rx {
            use futures::StreamExt as _;
            cx.spawn(async move |cx| {
                while let Some(ev) = rx.next().await {
                    match ev {
                        linux_ext::TrayEvent::OpenWindow => cx.update(open_from_tray),
                        linux_ext::TrayEvent::QuitApp => {
                            if cx.update(|cx| quit_from_tray(linux_ext::stop_tray, cx)) {
                                break;
                            }
                        }
                    }
                }
            })
            .detach();
        }

        cx.on_window_closed(|cx, _| {
            if workspace::no_windows(cx) {
                let decision = window_closed_decision(
                    has_active_jobs(),
                    settings::General::get(cx).keep_in_tray,
                    tray_icon_started(),
                );
                if decision == QuitDecision::HideToTray {
                    // Trim caches & working set so background tray mode uses minimal RAM.
                    index::release_memory();
                    icons::IconCache::global(cx).update(cx, |c, cx| c.clear_cache(cx));
                    preview::ThumbCache::global(cx).update(cx, |c, cx| c.clear_all(cx));
                    glass::release_gpu_memory(cx);
                    #[cfg(windows)]
                    folderfox_win::memory::trim_working_set();
                    #[cfg(target_os = "linux")]
                    linux_ext::trim_memory();
                    // Idle preview worker processes hold dozens of MB; let them
                    // exit cleanly off the UI thread and respawn on demand.
                    let _ = std::thread::Builder::new()
                        .name("folderfox-worker-stop".into())
                        .spawn(preview_client::shutdown_all);
                    return;
                }
                // Do not silently abort active transfers: keep the process alive
                // until they finish, then quit.
                if decision == QuitDecision::WaitForJobs {
                    wait_for_jobs_then_quit(cx, false);
                    return;
                }
                cx.quit();
            }
        })
        .detach();
        cx.on_app_quit(|_| async {
            #[cfg(windows)]
            folderfox_win::tray::stop();
            #[cfg(target_os = "linux")]
            linux_ext::stop_tray();
            index::flush();
            settings::flush_general_save();
            instance::release();
        })
        .detach();
        if let Some(rx) = requests {
            workspace::serve_requests(rx, cx);
        }
        workspace::serve_plugins(cx);
        downloads::serve(cx, workspace::show_folder);
        let general = settings::General::get(cx);
        plugins::apply(&general);
        cloud_vfs::set_plugin_prefs(general.plugins.clone());
        // Started by a plugin's helper with nothing else to show.
        if let Some(id) = instance::plugin_arg() {
            plugins::wake(&id);
        }
        if let Some(rx) = api_rx {
            workspace::serve_api(rx, cx);
        }
        updater::start_background(cx);
        plugin_updates::start_background(cx);
        if start_hidden {
            // `--no-window` opens no window; confirm here once GPUI is up.
            // Normal launches confirm inside `open_workspace` after the window opens.
            updater::confirm_startup_ok();
        } else {
            cx.activate(true);
        }
        // SIGTERM (logout/shutdown) quits through the normal path so settings,
        // session, tray and index flush on the UI thread.
        #[cfg(target_os = "linux")]
        cx.spawn(async move |cx| {
            loop {
                if SIGTERM_RECEIVED.load(Ordering::Acquire) {
                    let _ = cx.update(|cx| {
                        settings::flush_general_save();
                        if has_active_jobs() {
                            wait_for_jobs_then_quit(cx, true);
                        } else {
                            cx.quit();
                        }
                    });
                    break;
                }
                cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
            }
        })
        .detach();
    });
}

/// True while any file operation, download, background write, or updater work is in progress.
pub(crate) fn has_active_jobs() -> bool {
    any_active_job(
        ops::has_active_jobs() || ops::has_background_activity() || pane::batch_rename_active(),
        downloads::running().is_some() || download_list::all().iter().any(|r| r.job.is_some()),
        updater::progress().is_some() || mft_build::running(),
    )
}

fn any_active_job(file_ops: bool, downloads: bool, updater_or_index: bool) -> bool {
    file_ops || downloads || updater_or_index
}

/// True once the system has accepted this process's tray icon. Without one
/// ("Keep in tray" just switched on, or a desktop without a tray, such as
/// GNOME without AppIndicator) closing the last window must never leave the
/// app behind as an invisible process.
static TRAY_STARTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn tray_icon_started() -> bool {
    TRAY_STARTED.load(Ordering::Acquire)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuitDecision {
    QuitNow,
    WaitForJobs,
    HideToTray,
}

fn tray_quit_decision(active_jobs: bool) -> QuitDecision {
    if active_jobs { QuitDecision::WaitForJobs } else { QuitDecision::QuitNow }
}

fn window_closed_decision(active_jobs: bool, keep_in_tray: bool, tray_started: bool) -> QuitDecision {
    if keep_in_tray && tray_started {
        QuitDecision::HideToTray
    } else if active_jobs {
        QuitDecision::WaitForJobs
    } else {
        QuitDecision::QuitNow
    }
}

/// The tray icon asks for a window: opens one, or brings the open one forward.
fn open_from_tray(cx: &mut App) {
    cancel_quit_wait();
    if workspace::no_windows(cx) {
        workspace::open_main_window(cx);
    }
    cx.activate(true);
}

/// "Quit" of the tray icon. True: the program ends now. False: it waits for
/// running jobs, and the icon has to keep answering until then.
fn quit_from_tray(stop_tray: fn(), cx: &mut App) -> bool {
    if tray_quit_decision(has_active_jobs()) == QuitDecision::WaitForJobs {
        wait_for_jobs_then_quit(cx, true);
        return false;
    }
    stop_tray();
    cx.quit();
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitAction {
    KeepWaiting,
    CancelWait,
    Quit,
}

fn waiting_quit_action(active_jobs: bool, windows_open: bool, force: bool) -> WaitAction {
    if active_jobs {
        WaitAction::KeepWaiting
    } else if !force && windows_open {
        WaitAction::CancelWait
    } else {
        WaitAction::Quit
    }
}

/// A pending "quit once the jobs are done".
struct QuitWait {
    /// Number of the current wait: the loop of a cancelled one stops by it.
    ticket: u64,
    waiting: bool,
    /// Asked for in the tray: quits even if a window is open.
    force: bool,
}

impl QuitWait {
    const fn new() -> Self {
        Self { ticket: 0, waiting: false, force: false }
    }

    /// The ticket of a new wait; `None` when one runs already (`force` then
    /// applies to it).
    fn begin(&mut self, force: bool) -> Option<u64> {
        self.force |= force;
        if self.waiting {
            return None;
        }
        self.waiting = true;
        self.ticket += 1;
        Some(self.ticket)
    }

    fn cancel(&mut self) {
        self.waiting = false;
        self.force = false;
    }

    /// Whether the wait `ticket` is a forced one; `None` once it was cancelled.
    fn force_of(&self, ticket: u64) -> Option<bool> {
        (self.waiting && self.ticket == ticket).then_some(self.force)
    }
}

static QUIT_WAIT: std::sync::Mutex<QuitWait> = std::sync::Mutex::new(QuitWait::new());

fn quit_wait() -> std::sync::MutexGuard<'static, QuitWait> {
    QUIT_WAIT.lock().unwrap_or_else(|e| e.into_inner())
}

/// The user is back (a window opens or comes forward): the program must not
/// end under them when the jobs it was waiting for finish.
pub(crate) fn cancel_quit_wait() {
    quit_wait().cancel();
}

/// Keeps the process alive after the last window closed while transfers run.
/// `force` is a tray Quit: it quits once jobs finish even if a window is open.
/// `cancel_quit_wait` calls it off.
fn wait_for_jobs_then_quit(cx: &mut App, force: bool) {
    let Some(ticket) = quit_wait().begin(force) else { return };
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(std::time::Duration::from_millis(400)).await;
            let done = cx.update(|cx| {
                let Some(force) = quit_wait().force_of(ticket) else { return true };
                match waiting_quit_action(has_active_jobs(), !workspace::no_windows(cx), force) {
                    WaitAction::KeepWaiting => {
                        // If a job is paused or awaiting a conflict answer with no window
                        // open, reopen a window so the user is not stuck in an invisible hang.
                        if workspace::no_windows(cx) && ops::has_waiting_user_job() {
                            workspace::open_window(Vec::new(), cx);
                        }
                        false
                    }
                    WaitAction::CancelWait => {
                        cancel_quit_wait();
                        true
                    }
                    WaitAction::Quit => {
                        cancel_quit_wait();
                        cx.quit();
                        true
                    }
                }
            });
            if done {
                break;
            }
        }
    })
    .detach();
}

/// Every line is kept in memory for a problem report (`report::note`). With
/// FOLDERFOX_DEBUG=1: a line to stderr and, since a Windows release build has
/// no console, also to `%TEMP%\\folderfox-debug.log`.
pub(crate) fn debug_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("FOLDERFOX_DEBUG").is_some())
}

/// Replaces the current user's home folder in a log line with `~` (Unix) or
/// `%USERPROFILE%` (Windows) so debug logs carry no personal path.
pub(crate) fn redact_home(text: &str) -> String {
    let Some(home) = dirs::home_dir() else { return text.to_string() };
    let home = home.to_string_lossy();
    let home = home.trim_end_matches(['/', '\\']);
    let replacement = if cfg!(windows) { "%USERPROFILE%" } else { "~" };
    redact_home_with(text, home, replacement)
}

fn redact_home_with(text: &str, home: &str, replacement: &str) -> String {
    let mut out = redact_path_prefix(text, home, replacement);
    if home.contains('\\') {
        let escaped = home.replace('\\', "\\\\");
        out = redact_path_prefix(&out, &escaped, replacement);
    }
    out
}

/// Replaces `prefix` when it appears as a whole path prefix (not inside a
/// longer name such as `/home/alice2`). Windows paths match ASCII-insensitively.
fn redact_path_prefix(text: &str, prefix: &str, replacement: &str) -> String {
    if prefix.is_empty() {
        return text.to_string();
    }
    let case_insensitive = cfg!(windows) || prefix.contains('\\');
    let bytes = text.as_bytes();
    let pbytes = prefix.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let matched = if case_insensitive {
            text.get(i..i + prefix.len()).is_some_and(|s| s.eq_ignore_ascii_case(prefix))
        } else {
            bytes[i..].starts_with(pbytes)
        };
        if matched {
            let before = text[..i].chars().next_back();
            let after = text[i + prefix.len()..].chars().next();
            let before_ok = before.is_none_or(|c| !c.is_alphanumeric() && c != '_');
            let after_ok = after.is_none_or(|c| {
                matches!(c, '/' | '\\') || c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '}' | ',' | ';' | ':')
            });
            if before_ok && after_ok {
                out.push_str(replacement);
                i += prefix.len();
                continue;
            }
        }
        let Some(ch) = text[i..].chars().next() else { break };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn write_debug_log(line: std::fmt::Arguments) {
    let line = redact_home(&line.to_string());
    report::note(line.clone());
    if !debug_enabled() {
        return;
    }
    eprintln!("[folderfox] {line}");
    if cfg!(windows) {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(std::env::temp_dir().join("folderfox-debug.log"))
        {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// `debug_log!("...", args)`: see `write_debug_log`.
macro_rules! debug_log {
    ($($arg:tt)*) => { $crate::write_debug_log(format_args!($($arg)*)) };
}
pub(crate) use debug_log;

/// 0 on success; the error goes to stderr.
fn exit_code(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("folderfox: {e}");
            1
        }
    }
}

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        AppWindow,
        Archive,
        ArrowDown,
        ArrowLeftRight,
        ArrowRightLeft,
        ArrowUp,
        ArrowUpDown,
        CalendarClock,
        ChartPie,
        CirclePlus,
        Clipboard,
        ClipboardPaste,
        Clock,
        Cloud,
        Code,
        Columns2,
        Columns3,
        Command,
        Copy,
        CopyPlus,
        Disc3,
        Download,
        ExternalLink,
        Eye,
        EyeOff,
        File,
        FilePlus,
        FileText,
        Files,
        Folder,
        FolderInput,
        FolderPlus,
        FolderSearch,
        FolderTree,
        Gauge,
        GitBranch,
        GitCommitHorizontal,
        HardDrive,
        House,
        Image,
        Images,
        Info,
        Layers,
        LayoutDashboard,
        LayoutGrid,
        LayoutList,
        Link,
        List,
        ListChecks,
        ListFilter,
        Lock,
        Monitor,
        Music,
        Package,
        PackageOpen,
        Pencil,
        PencilLine,
        Pin,
        PinOff,
        Puzzle,
        Redo2,
        RefreshCw,
        RotateCcw,
        RotateCw,
        ScanEye,
        Scissors,
        Search,
        Send,
        Shapes,
        Share2,
        ShieldCheck,
        SlidersHorizontal,
        SquareArrowOutUpRight,
        SquareCheck,
        SquareMenu,
        Table2,
        Tag,
        Terminal,
        Trash,
        TriangleAlert,
        Undo2,
        Upload,
        User,
        UserPen,
        Video,
        WandSparkles,
        Wrench,
        X,
    ]
);

struct FolderFoxAssets;

impl gpui_kit::AssetSource for FolderFoxAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if let Some(b) = ExtraIcons.load(path)? {
            return Ok(Some(b));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<gpui_kit::SharedString>> {
        let mut out = gpui_kit::assets::Assets.list(path)?;
        out.extend(ExtraIcons.list(path)?);
        Ok(out)
    }
}

#[cfg(test)]
mod asset_tests {
    use super::FolderFoxAssets;
    use gpui_kit::AssetSource as _;
    use gpui_kit::assets::IconName as Lucide;

    #[test]
    fn key_and_extra_lucide_icons_load() {
        let icons = [
            Lucide::GitCommitHorizontal,
            Lucide::UserPen,
            Lucide::Upload,
            Lucide::GitBranch,
            Lucide::FolderOpen,
            Lucide::Ellipsis,
            Lucide::Settings2,
            Lucide::ChevronDown,
            Lucide::ChevronLeft,
            Lucide::ChevronRight,
            Lucide::Check,
        ];
        for icon in icons {
            let path = icon.path();
            let loaded = FolderFoxAssets.load(path.as_ref()).expect("asset load");
            assert!(loaded.is_some(), "missing icon asset: {path}");
        }
    }
}

#[cfg(target_os = "linux")]
static SIGTERM_RECEIVED: AtomicBool = AtomicBool::new(false);

/// Only stores a flag: signal handlers must stay async-signal-safe.
#[cfg(target_os = "linux")]
extern "C" fn on_sigterm(_signal: libc::c_int) {
    SIGTERM_RECEIVED.store(true, Ordering::Release);
}

/// Turns SIGTERM into the normal app quit so pending settings are flushed.
#[cfg(target_os = "linux")]
fn install_sigterm_handler() {
    // SAFETY: `on_sigterm` only stores to an atomic flag.
    unsafe {
        libc::signal(libc::SIGTERM, on_sigterm as *const () as libc::sighandler_t);
    }
}

/// Shared GPUI + FolderFox initialization used by the main window and Linux picker.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn run_app(f: impl FnOnce(&mut App) + 'static) {
    gpui_kit::application().with_assets(FolderFoxAssets).run(move |cx: &mut App| {
        gpui_kit::init(cx);
        gpui_kit::base::set_popups_beyond_window(false, cx);
        settings::init_appearance(cx);
        settings::init_preview_settings(cx);
        settings::init_general(cx);
        motion::init(cx);
        place_names::init(cx);
        tags::init(cx);
        shelf::init(cx);
        prop_chooser::init(cx);
        icons::IconCache::init(cx);
        preview::ThumbCache::init(cx);
        // After gpui_kit::init: the keymap snapshots the library's bindings.
        keymap::init(cx);
        f(cx);
    });
}

#[cfg(test)]
mod tests {
    use super::{
        QuitDecision, QuitWait, WaitAction, any_active_job, redact_home_with, redact_path_prefix, tray_quit_decision,
        waiting_quit_action, window_closed_decision,
    };

    #[test]
    fn active_jobs_cover_operations_downloads_and_updates() {
        assert!(!any_active_job(false, false, false));
        assert!(any_active_job(true, false, false));
        assert!(any_active_job(false, true, false));
        assert!(any_active_job(false, false, true));
    }

    #[test]
    fn tray_quit_and_window_close_wait_for_active_jobs() {
        assert_eq!(tray_quit_decision(false), QuitDecision::QuitNow);
        assert_eq!(tray_quit_decision(true), QuitDecision::WaitForJobs);
        // Keep in tray only when the tray icon really exists.
        assert_eq!(window_closed_decision(false, true, true), QuitDecision::HideToTray);
        assert_eq!(window_closed_decision(false, true, false), QuitDecision::QuitNow);
        assert_eq!(window_closed_decision(true, true, false), QuitDecision::WaitForJobs);
        assert_eq!(window_closed_decision(false, false, true), QuitDecision::QuitNow);
        assert_eq!(window_closed_decision(true, false, false), QuitDecision::WaitForJobs);
        // Waiting never quits while jobs run; a reopened window cancels a
        // plain wait but a tray Quit still quits once jobs finish.
        assert_eq!(waiting_quit_action(true, true, true), WaitAction::KeepWaiting);
        assert_eq!(waiting_quit_action(true, false, false), WaitAction::KeepWaiting);
        assert_eq!(waiting_quit_action(false, true, false), WaitAction::CancelWait);
        assert_eq!(waiting_quit_action(false, true, true), WaitAction::Quit);
        assert_eq!(waiting_quit_action(false, false, false), WaitAction::Quit);
    }

    #[test]
    fn opening_a_window_cancels_the_pending_quit() {
        let mut wait = QuitWait::new();
        let first = wait.begin(false).unwrap();
        assert_eq!(wait.force_of(first), Some(false));
        // A tray Quit joins the wait that runs already.
        assert_eq!(wait.begin(true), None);
        assert_eq!(wait.force_of(first), Some(true));
        // A window opened: the running loop ends, also after the window is gone.
        wait.cancel();
        assert_eq!(wait.force_of(first), None);
        // Quit works again, and the old loop does not wake up with it.
        let second = wait.begin(false).unwrap();
        assert_eq!(wait.force_of(first), None);
        assert_eq!(wait.force_of(second), Some(false));
    }

    #[test]
    fn debug_log_redacts_home_paths() {
        assert_eq!(
            redact_path_prefix("open /home/alice/Documents/report.txt failed", "/home/alice", "~"),
            "open ~/Documents/report.txt failed"
        );
        assert_eq!(redact_path_prefix("at /home/alice", "/home/alice", "~"), "at ~");
        assert_eq!(
            redact_home_with(r"open C:\Users\Alice\Documents\report.txt failed", r"C:\Users\Alice", "%USERPROFILE%"),
            r"open %USERPROFILE%\Documents\report.txt failed"
        );
        // Debug-formatted Windows PathBufs double every backslash.
        assert_eq!(
            redact_home_with(
                r#"open "C:\\Users\\Alice\\Documents\\report.txt" failed"#,
                r"C:\Users\Alice",
                "%USERPROFILE%",
            ),
            r#"open "%USERPROFILE%\\Documents\\report.txt" failed"#
        );
        assert_eq!(
            redact_home_with(r#"at "C:\\Users\\Alice""#, r"C:\Users\Alice", "%USERPROFILE%"),
            r#"at "%USERPROFILE%""#
        );
        // Lowercased Windows paths (e.g. index keys) are also redacted.
        assert_eq!(
            redact_home_with(r"open c:\users\alice\docs\a.txt", r"C:\Users\Alice", "%USERPROFILE%"),
            r"open %USERPROFILE%\docs\a.txt"
        );
        // A longer user name or unrelated folder is left alone.
        assert_eq!(redact_path_prefix("at /home/alice2/x", "/home/alice", "~"), "at /home/alice2/x");
        assert_eq!(redact_path_prefix("at /srv/home/alice/x", "/home/alice", "~"), "at /srv/home/alice/x");
        // URIs contain the home path after slashes and are still redacted.
        assert_eq!(redact_path_prefix("in file:///home/alice/a", "/home/alice", "~"), "in file://~/a");
        // Empty home leaves the line untouched.
        assert_eq!(redact_path_prefix("at /x", "", "~"), "at /x");
    }
}
