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
#[cfg(test)]
use folderfox_core::bench;
mod parent_columns;
mod semantic_ui;
mod signals;
#[cfg(test)]
mod test_support;
mod api;
mod apps;
mod cloud_ui;
mod archive_dialog;
mod askpass;
mod columns;
mod commands;
use folderfox_index::folder_sizes;
mod convert_photo_ui;
mod convert_ui;
mod compare_ui;
mod file_compare_ui;
mod design;
mod connect;
#[cfg(feature = "dev")]
mod devdata;
mod disk_usage;
mod downloads;
mod downloads_ui;
mod dupes;
mod engine_hooks;
use folderfox_engine::{
    cloud_store, cloud_vfs, disk_cleanup, dupes as dupe_scan, fs, gvfs, history, hooks, location, netcache, new_file, ops,
    recent_files, sshconfig, sshfs, trash,
};
#[cfg(target_os = "linux")]
use folderfox_engine::{clipboard_serve, linux_ext};
#[cfg(target_os = "macos")]
use folderfox_engine::macos;
use folderfox_convert::{convert, convert_craft};
use folderfox_media::{content_search, model3d, photo_codecs, preview_client, viewers};
#[cfg(not(windows))]
use folderfox_media::portable_props;
mod gesture;
use folderfox_git::{git_data, gitcmd};
use folderfox_services::{
    catalog_http, defaultfm, deps, devtools, disk_tree, download_list, everything, index, instance, lang_store, mft_build,
    player, report, rotate, ui_stall, util, wsl,
};
#[cfg(target_os = "linux")]
use folderfox_services::portal;
mod git_ui;
mod glass;
mod hash;
mod i18n;
mod icon_fd;
mod icon_store;
mod icon_theme;
mod fluent_icons;
mod ui_icons;
mod icons;
mod keymap;
mod likes_store;
mod localsend_ui;
mod look;
mod menu;
mod motion;
mod ops_ui;
mod pane;
mod picker;
mod palette;
mod perf;
mod plugin_updates;
mod plugins;
mod plugins_ui;
mod programs_ui;
mod prop_chooser;
mod props;
mod preview;
mod session;
mod settings;
mod settings_file;
mod workspace_tools;
mod convert_radial_ui;
mod theme_store;
// Palettes and design tokens, from `folderfox-theme`.
use folderfox_theme::themes;
mod tree;
mod updater;
mod updater_ui;
#[cfg(windows)]
use folderfox_win::winutil;
mod workspace;
// The shared look and the small windows.
use folderfox_ui::ui;
#[cfg(feature = "dev")]
use folderfox_panels::collections_ui;
use folderfox_panels::{
    custom_actions_ui, file_progress, organizer, place_names, shelf, speedtest, tags, time_machine_ui,
};
// Desktop integration, from `folderfox-shell`.
#[cfg(windows)]
use folderfox_shell::change_owner;
use folderfox_shell::{dragout, prevhandler, shellmenu, sysaccent, wallpaper};

pub(crate) use folderfox_core::debug_log;

use gpui_kit::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

fn main() {
    engine_hooks::init();
    index::init();
    // Headless file conversion: `folderfox convert --to <ext> [--out <dir>] <files...>`.
    if std::env::args_os().nth(1).is_some_and(|a| a == "convert" || a == "--convert") {
        std::process::exit(convert::run_cli(std::env::args_os().skip(2)));
    }
    // The optional background indexer: no window, no GPUI.
    if std::env::args_os().nth(1).is_some_and(|a| a == folderfox_index::agent::ARGUMENT) {
        folderfox_index::agent::run();
        return;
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
    let start_hidden = cfg!(any(windows, target_os = "linux"))
        && std::env::args_os().any(|a| a.to_str() == Some("--no-window"));
    NO_SESSION.store(
        has_no_session_arg(std::env::args_os().skip(1)),
        Ordering::Release,
    );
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
        folderfox_index::agent::app_started();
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
            folderfox_index::agent::app_quitting();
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
static NO_SESSION: AtomicBool = AtomicBool::new(false);

/// True when launched with `--no-session` to skip restoring previous session tabs.
#[allow(dead_code)]
pub(crate) fn no_session() -> bool {
    NO_SESSION.load(Ordering::Acquire)
}

fn has_no_session_arg<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    args.into_iter()
        .any(|a| a.as_ref() == std::ffi::OsStr::new("--no-session"))
}

pub(crate) fn tray_icon_started() -> bool {
    TRAY_STARTED.load(Ordering::Acquire)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuitDecision {
    QuitNow,
    WaitForJobs,
    HideToTray,
}

#[cfg(any(windows, target_os = "linux", test))]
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
#[cfg(any(windows, target_os = "linux"))]
fn open_from_tray(cx: &mut App) {
    cancel_quit_wait();
    if workspace::no_windows(cx) {
        workspace::open_main_window(cx);
        cx.activate(true);
    } else {
        workspace::show_existing_window(cx);
    }
}

/// "Quit" of the tray icon. True: the program ends now. False: it waits for
/// running jobs, and the icon has to keep answering until then.
#[cfg(any(windows, target_os = "linux"))]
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
        Binary,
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
        FileDiff,
        FilePlus,
        FileText,
        Files,
        Folder,
        FolderArchive,
        FolderGit2,
        FolderInput,
        FolderPlus,
        FolderSearch,
        FolderSync,
        FolderTree,
        Gauge,
        GitBranch,
        GitCommitHorizontal,
        GitCompare,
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
        LockOpen,
        Monitor,
        Music,
        Package,
        PackageOpen,
        PackagePlus,
        Pencil,
        PencilLine,
        Pin,
        PinOff,
        Plug,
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
        Shield,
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
        if let Some(bytes) = ui_icons::asset(path) {
            return Ok(Some(std::borrow::Cow::Owned(bytes)));
        }
        let path = path.strip_prefix("stock/").unwrap_or(path);
        if let Some(b) = ExtraIcons.load(path)? {
            return Ok(Some(b));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<gpui_kit::SharedString>> {
        let path = path.strip_prefix("stock/").unwrap_or(path);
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
            Lucide::Binary,
            Lucide::FileDiff,
            Lucide::FolderArchive,
            Lucide::FolderGit2,
            Lucide::FolderSync,
            Lucide::GitCompare,
            Lucide::LockOpen,
            Lucide::PackagePlus,
            Lucide::Plug,
            Lucide::Shield,
        ];
        for icon in icons {
            let path = icon.path();
            let loaded = FolderFoxAssets.load(path.as_ref()).expect("asset load");
            assert!(loaded.is_some(), "missing icon asset: {path}");
        }
    }

    #[test]
    fn stock_icons_load_through_folderfox_assets() {
        use gpui_kit::component::IconNamed as _;
        for name in [
            gpui_kit::component::IconName::Folder,
            gpui_kit::component::IconName::File,
            gpui_kit::component::IconName::Globe,
        ] {
            let path = format!("stock/{}", name.path());
            let bytes = FolderFoxAssets
                .load(&path)
                .expect("stock icon load")
                .unwrap_or_else(|| panic!("missing stock icon asset: {path}"));
            assert!(bytes.windows(4).any(|w| w == b"<svg"), "not an SVG: {path}");
        }
        for &name in crate::icons::STOCK_ENTRY_ICONS {
            let path = format!("stock/{}", name.path());
            let bytes = FolderFoxAssets
                .load(&path)
                .expect("stock entry icon load")
                .unwrap_or_else(|| panic!("missing stock entry icon asset: {path}"));
            assert!(bytes.windows(4).any(|w| w == b"<svg"), "not an SVG: {path}");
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

#[cfg(target_os = "macos")]
actions!(folderfox_app, [About, Quit]);

#[cfg(any(target_os = "macos", test))]
fn macos_menu_bar() -> Vec<Menu> {
    #[cfg(target_os = "macos")]
    let (about_action, quit_action) = (About, Quit);
    #[cfg(not(target_os = "macos"))]
    let (about_action, quit_action) = (workspace::OpenSettings, workspace::OpenSettings);
    vec![
        Menu::new("FolderFox").items([
            MenuItem::action(i18n::tr("О программе"), about_action),
            MenuItem::separator(),
            MenuItem::action(i18n::tr("Настройки"), workspace::OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(i18n::tr("Выход"), quit_action),
        ]),
        Menu::new(i18n::tr("Файл")).items([
            MenuItem::action(i18n::tr("Новая вкладка"), workspace::NewTab),
            MenuItem::action(i18n::tr("Новое окно"), workspace::NewWindow),
            MenuItem::separator(),
            MenuItem::action(i18n::tr("Закрыть вкладку"), workspace::CloseTab),
        ]),
        Menu::new(i18n::tr("Изменить")).items([
            MenuItem::os_action(i18n::tr("Отменить"), workspace::Undo, OsAction::Undo),
            MenuItem::os_action(i18n::tr("Повторить"), workspace::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action(i18n::tr("Вырезать"), pane::CutFiles, OsAction::Cut),
            MenuItem::os_action(i18n::tr("Копировать"), pane::CopyFiles, OsAction::Copy),
            MenuItem::os_action(i18n::tr("Вставить"), pane::PasteFiles, OsAction::Paste),
            MenuItem::os_action(i18n::tr("Выделить всё"), pane::SelectAll, OsAction::SelectAll),
        ]),
    ]
}

/// Opens a centered About dialog on the active window (or opens a window if none exist).
#[cfg(target_os = "macos")]
fn open_about_dialog(cx: &mut App) {
    let Some(window) = cx.active_window().or_else(|| cx.windows().into_iter().next()) else {
        workspace::open_main_window(cx);
        return;
    };
    let _ = window.update(cx, |_, window, cx| {
        use crate::ui::CenteredDialog as _;
        use gpui_kit::component::button::Button;
        use gpui_kit::component::{Sizable as _, WindowExt as _, h_flex};
        let _ = window.open_centered(cx, |dialog, _, cx| {
            dialog
                .title(crate::ui::dialog_title(i18n::tr("О программе")))
                .w(ui::s(420.))
                .child(about::header(cx))
                .footer(
                crate::ui::Commands::default().child(
                        Button::new("mac-about-close")
                            .small()
                            .label(i18n::tr("Закрыть"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
        });
    });
}

/// Installs the native macOS menu bar and global `Cmd+Q` / About handlers.
#[cfg(target_os = "macos")]
fn install_macos_menu(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| {
        settings::flush_general_save();
        if has_active_jobs() {
            wait_for_jobs_then_quit(cx, true);
        } else {
            cx.quit();
        }
    });
    cx.on_action(|_: &About, cx| open_about_dialog(cx));
    cx.set_menus(macos_menu_bar());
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
        #[cfg(target_os = "macos")]
        {
            install_macos_menu(cx);
            macos::preflight_folder_permissions();
        }
        f(cx);
    });
}

#[cfg(test)]
mod tests {
    use super::{
        QuitDecision, QuitWait, WaitAction, any_active_job, tray_quit_decision,
        waiting_quit_action, window_closed_decision,
    };

    #[test]
    fn macos_menu_bar_has_app_file_and_edit_menus() {
        let menus = super::macos_menu_bar();
        assert_eq!(menus.len(), 3);
        assert_eq!(menus[0].name.as_ref(), "FolderFox");
        assert!(menus[0].items.len() >= 5);
        assert!(menus[1].items.len() >= 4);
        assert!(menus[2].items.len() >= 6);
    }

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
    fn parses_no_session_cli_flag() {
        assert!(super::has_no_session_arg(["--no-session"]));
        assert!(super::has_no_session_arg(["/tmp", "--no-session"]));
        assert!(!super::has_no_session_arg(["--no-window", "/tmp"]));
        assert!(!super::has_no_session_arg(std::iter::empty::<&str>()));
    }
}
