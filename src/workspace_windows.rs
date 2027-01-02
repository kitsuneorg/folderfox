//! Opening targets, window size and creation, launch requests, the JSON API and UI scale.

use super::*;

/// A path from the saved session, kept exactly as saved. Virtual tabs have no
/// filesystem folder to probe and must never fall back to Home; network/UNC
/// paths would block the UI thread. The pane's async loader reports a missing
/// local folder.
pub(super) fn restore_session_path(p: PathBuf) -> PathBuf {
    // No filesystem probe here: virtual URIs have no folder to check, and
    // probing network/UNC paths blocks the UI thread. The pane loader reports
    // missing folders once the tab opens.
    p
}

/// Paths that are places rather than local filesystem entries and can be
/// resolved without touching the disk.
fn is_virtual_path(p: &Path) -> bool {
    !crate::location::Location::parse(p).is_on_disk()
}

pub(super) fn resolve_virtual_target(p: &Path) -> Option<TabSpec> {
    is_virtual_path(p).then(|| TabSpec::folder(p.to_path_buf()))
}

/// Resolves a local folder (or a file's folder with the cursor on it).
/// Blocking filesystem checks: call it off the UI thread.
pub(super) fn resolve_local_target(p: &Path) -> Option<TabSpec> {
    if p.is_dir() {
        return Some(TabSpec::folder(p.to_path_buf()));
    }
    if p.is_file() {
        let parent = p.parent()?.to_path_buf();
        return Some(TabSpec { left: parent, select: Some(fs::display_name(p)), ..TabSpec::default() });
    }
    None
}

/// Splits paths into virtual targets that can open immediately and local
/// paths that have to be checked on a background thread.
pub(super) fn split_targets(paths: Vec<PathBuf>) -> (Vec<TabSpec>, Vec<PathBuf>) {
    let mut ready = Vec::new();
    let mut local = Vec::new();
    for p in paths {
        match resolve_virtual_target(&p) {
            Some(spec) => ready.push(spec),
            None => local.push(p),
        }
    }
    (ready, local)
}

/// Folder (or the folder of a file, with the cursor on it) to open for `p`.
fn resolve_target(p: &Path) -> Option<TabSpec> {
    resolve_virtual_target(p).or_else(|| resolve_local_target(p))
}

/// First-run window size: about 70% of the primary display (logical px),
/// at least 900x600 and never larger than the display.
pub fn window_size_for(display: Size<Pixels>) -> Size<Pixels> {
    let (dw, dh) = (f32::from(display.width), f32::from(display.height));
    let w = (dw * 0.7).max(900.).min(dw.max(1.));
    let h = (dh * 0.7).max(600.).min(dh.max(1.));
    size(px(w.round()), px(h.round()))
}

fn default_window_size(cx: &App) -> Size<Pixels> {
    match cx.primary_display() {
        Some(d) => window_size_for(d.bounds().size),
        None => size(px(1200.), px(760.)),
    }
}

/// Saved bounds that no longer fit (smaller or moved display): shrink to the
/// display they mostly sit on, or centre on the primary one when none does.
pub fn fit_rect(saved: Bounds<Pixels>, displays: &[Bounds<Pixels>]) -> Bounds<Pixels> {
    let Some(first) = displays.first() else { return saved };
    let c = saved.center();
    let target = displays.iter().find(|d| d.contains(&c)).copied();
    let on = target.unwrap_or(*first);
    let w = saved.size.width.min(on.size.width);
    let h = saved.size.height.min(on.size.height);
    let (mut x, mut y) = (saved.origin.x, saved.origin.y);
    if target.is_none() {
        x = on.origin.x + (on.size.width - w) / 2.;
        y = on.origin.y + (on.size.height - h) / 2.;
    }
    x = x.max(on.origin.x).min(on.origin.x + on.size.width - w);
    y = y.max(on.origin.y).min(on.origin.y + on.size.height - h);
    Bounds::new(point(x, y), size(w, h))
}

fn fit_to_displays(saved: Bounds<Pixels>, cx: &App) -> Bounds<Pixels> {
    let mut displays: Vec<Bounds<Pixels>> = cx.displays().iter().map(|d| d.bounds()).collect();
    if let Some(p) = cx.primary_display() {
        let pb = p.bounds();
        displays.retain(|b| *b != pb);
        displays.insert(0, pb);
    }
    fit_rect(saved, &displays)
}

fn window_options(cx: &App) -> WindowOptions {
    // Later windows are shifted so they do not cover the first exactly.
    let n = cx.windows().len().min(8) as f32;
    let mut wb = None;
    if cx.windows().is_empty()
        && let Some(saved) = session::load()
        && let Some([x, y, w, h]) = saved.window_bounds
        && x.is_finite()
        && y.is_finite()
        && (400.0..=16000.0).contains(&w)
        && (300.0..=16000.0).contains(&h)
    {
        let bounds = fit_to_displays(Bounds::new(point(px(x), px(y)), size(px(w), px(h))), cx);
        wb = Some(if saved.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        });
    }
    let window_bounds = wb.unwrap_or_else(|| {
        let mut bounds = Bounds::centered(None, default_window_size(cx), cx);
        bounds.origin.x += px(28. * n);
        bounds.origin.y += px(28. * n);
        WindowBounds::Windowed(bounds)
    });
    WindowOptions {
        window_bounds: Some(window_bounds),
        window_min_size: Some(size(px(500.), px(420.))),
        window_background: crate::glass::behind(cx),
        // Matches folderfox.desktop, so Linux docks show the icon.
        app_id: Some("folderfox".into()),
        // The workspace draws its own title bar with the tabs in it.
        titlebar: Some(TitlebarOptions {
            title: Some(concat!("FolderFox ", env!("CARGO_PKG_VERSION")).into()),
            ..gpui_kit::component::TitleBar::title_bar_options()
        }),
        // Linux: no server frame on top of ours.
        #[cfg(target_os = "linux")]
        window_decorations: Some(WindowDecorations::Client),
        ..gpui_kit::component::TitleBar::window_options()
    }
}

/// Windows asked for but not on the screen yet: the system opens them later.
static OPENING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// No window is open and none is on its way.
pub fn no_windows(cx: &App) -> bool {
    OPENING.load(std::sync::atomic::Ordering::Relaxed) == 0 && cx.windows().is_empty()
}

/// The first window: restores the session.
pub fn open_main_window(cx: &mut App) {
    open_workspace(None, cx);
}

/// Another window with one tab per path (no session restore or saving).
pub fn open_window(paths: Vec<PathBuf>, cx: &mut App) {
    open_window_tabs(paths.into_iter().map(TabSpec::folder).collect(), cx);
}

pub(super) fn open_window_tabs(tabs: Vec<TabSpec>, cx: &mut App) {
    open_workspace(Some(tabs), cx);
}

fn open_workspace(tabs: Option<Vec<TabSpec>>, cx: &mut App) {
    use std::sync::atomic::Ordering::Relaxed;
    crate::cancel_quit_wait();
    crate::glass::ensure_gpu_ready(cx);
    let options = window_options(cx);
    OPENING.fetch_add(1, Relaxed);
    let opened = gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| Workspace::build(tabs, window, cx)));
    cx.spawn(async move |cx| {
        let result = opened.await;
        OPENING.fetch_sub(1, Relaxed);
        match result {
            Ok(_) => crate::updater::confirm_startup_ok(),
            Err(e) => {
                eprintln!("folderfox: cannot open the window: {e}");
                crate::report::note(format!("cannot open the window: {e}"));
                cx.update(|cx| {
                    if no_windows(cx)
                        && !(crate::settings::General::get(cx).keep_in_tray && crate::tray_icon_started())
                    {
                        cx.quit();
                    }
                });
            }
        }
    })
    .detach();
}

pub(crate) fn present_user_window(window: &mut Window) {
    #[cfg(windows)]
    if let Some(hwnd) = crate::look::hwnd(window) {
        use windows::Win32::UI::WindowsAndMessaging::*;
        // Restore only minimized windows, preserving the previous maximized state.
        unsafe {
            let _ = ShowWindow(hwnd, if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
            let _ = SetForegroundWindow(hwnd);
        }
    }
    window.activate_window();
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn show_existing_window(cx: &mut App) {
    present_request_specs(Vec::new(), false, cx);
}

/// Opens resolved request targets, or brings the window forward when a plain
/// second launch handed over nothing usable.
fn present_request_specs(specs: Vec<TabSpec>, in_window: bool, cx: &mut App) {
    cx.activate(true);
    crate::cancel_quit_wait();
    let main = Mains::latest(cx);
    if specs.is_empty() {
        // A plain second launch just brings the window forward.
        match main {
            Some((handle, _)) => {
                let _ = handle.update(cx, |_, window, _| present_user_window(window));
            }
            None => {
                open_window_tabs(Vec::new(), cx);
            }
        }
        return;
    }
    if !in_window && let Some((handle, ws)) = main {
        let tabs = specs.clone();
        let done = handle
            .update(cx, move |_, window, cx| {
                let _ = ws.update(cx, |ws, cx| {
                    for spec in tabs {
                        ws.open_spec(spec, window, cx);
                    }
                });
                present_user_window(window);
            })
            .is_ok();
        if done {
            return;
        }
    }
    open_window_tabs(specs, cx);
}

/// Applies the folders another launch handed over, as the setting says.
fn handle_request(req: crate::instance::Request, cx: &mut App) {
    if let Some(id) = &req.plugin {
        // A link from the browser must not pull the window over the page.
        crate::plugins::wake(id);
        return;
    }
    let in_window = req.new_window || crate::settings::General::get(cx).folder_target == "window";
    let (ready, local) = split_targets(req.paths);
    let had_ready = !ready.is_empty();
    if had_ready {
        present_request_specs(ready, in_window, cx);
    }
    if local.is_empty() {
        if !had_ready {
            present_request_specs(Vec::new(), in_window, cx);
        }
        return;
    }
    cx.spawn(async move |cx| {
        let specs = cx
            .background_spawn(async move { local.iter().filter_map(|p| resolve_local_target(p)).collect::<Vec<_>>() })
            .await;
        cx.update(|cx| {
            if !had_ready || !specs.is_empty() {
                present_request_specs(specs, in_window, cx);
            }
        });
    })
    .detach();
}

/// Handles requests from other launches on the UI thread.
pub fn serve_requests(mut rx: futures::channel::mpsc::UnboundedReceiver<crate::instance::Request>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Some(req) = rx.next().await {
            // The window the folders belong in may still be opening.
            for _ in 0..100 {
                if OPENING.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                    break;
                }
                cx.background_executor().timer(std::time::Duration::from_millis(30)).await;
            }
            cx.update(|cx| handle_request(req, cx));
        }
    })
    .detach();
}

/// The window used last.
pub fn latest_window(cx: &mut App) -> Option<AnyWindowHandle> {
    Mains::latest(cx).map(|(handle, _)| handle)
}

/// Shows a folder as another program would ask for it.
pub fn show_folder(dir: &Path, cx: &mut App) {
    handle_request(crate::instance::Request { paths: vec![dir.to_path_buf()], ..Default::default() }, cx);
}

/// Handles plugin events on the UI thread.
pub fn serve_plugins(cx: &mut App) {
    let mut rx = crate::plugins::events();
    cx.spawn(async move |cx| {
        while let Some(event) = rx.next().await {
            cx.update(|cx| match event {
                crate::plugins::Event::Say(name, text) => {
                    if let Some((handle, _)) = Mains::latest(cx) {
                        let _ = handle.update(cx, |_, window, cx| {
                            window.push_notification(format!("{name}: {text}"), cx);
                        });
                    }
                }
                crate::plugins::Event::Open(dir) => {
                    if let Some((handle, ws)) = Mains::latest(cx) {
                        let _ = handle.update(cx, |_, window, cx| {
                            let _ = ws.update(cx, |ws, cx| ws.open_tab(dir, window, cx));
                        });
                    }
                }
                crate::plugins::Event::Refresh(path) => {
                    let mains = cx.default_global::<Mains>().0.clone();
                    for (handle, ws) in mains {
                        let path = path.clone();
                        let _ = handle.update(cx, |_, _, cx| {
                            let _ = ws.update(cx, |ws, cx| ws.reload_panes_for(&path, cx));
                        });
                    }
                }
                crate::plugins::Event::CopyText(text) => {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
                    if let Some((handle, _)) = Mains::latest(cx) {
                        let _ = handle.update(cx, |_, window, cx| {
                            window.push_notification(tr("Скопировано в буфер обмена"), cx);
                        });
                    }
                }
                crate::plugins::Event::OpenUrl(url) => {
                    if url.starts_with("https://") {
                        cx.open_url(&url);
                    }
                }
            });
        }
    })
    .detach();
}

/// Handles local JSON API calls (from CLI `--api` and Windows `WM_COPYDATA`) on the UI thread.
pub fn serve_api(mut rx: futures::channel::mpsc::UnboundedReceiver<crate::instance::ApiCall>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Some((raw, reply_tx)) = rx.next().await {
            let reply = cx.update(|cx| crate::api::handle_json(&raw, cx));
            let _ = reply_tx.send(reply);
        }
    })
    .detach();
}

/// Returns a JSON snapshot of open FolderFox windows, tabs, active paths, and selection.
pub fn api_state(cx: &mut App) -> serde_json::Value {
    let mains = cx.default_global::<Mains>().0.clone();
    let mut windows = Vec::new();
    for (_, weak_ws) in mains {
        let Some(ws_ent) = weak_ws.upgrade() else { continue };
        let ws = ws_ent.read(cx);
        let active_ix = ws.active;
        let tabs: Vec<serde_json::Value> = ws
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let p = t.active().read(cx);
                serde_json::json!({
                    "index": i,
                    "active": i == active_ix,
                    "path": p.path.to_string_lossy(),
                    "title": p.title(),
                    "dual": t.layout.is_split(),
                })
            })
            .collect();
        let active_pane = ws.pane().read(cx);
        let selected: Vec<String> = active_pane
            .selected_paths()
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        windows.push(serde_json::json!({
            "active_tab": active_ix,
            "active_path": active_pane.path.to_string_lossy(),
            "selected": selected,
            "tabs": tabs,
        }));
    }
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "windows": windows,
    })
}

fn apply_api_open(spec: TabSpec, new_tab: bool, cx: &mut App) {
    crate::cancel_quit_wait();
    if let Some((handle, ws)) = Mains::latest(cx) {
        let _ = handle.update(cx, move |_, window, cx| {
            let _ = ws.update(cx, |ws, cx| {
                ws.close_overlays(cx);
                if new_tab {
                    ws.open_spec(spec, window, cx);
                } else {
                    let pane = ws.pane().clone();
                    pane.update(cx, |p, cx| {
                        p.navigate(spec.left.clone(), window, cx);
                        if let Some(sel) = spec.select.clone() {
                            p.select_name(sel);
                        }
                    });
                }
            });
            present_user_window(window);
        });
        cx.activate(true);
    } else {
        open_window_tabs(vec![spec], cx);
        cx.activate(true);
    }
}

/// Navigates the active window (or opens a new tab/window) to `path` via the JSON API.
pub fn api_open(path: PathBuf, new_tab: bool, select: Option<String>, cx: &mut App) {
    if select.is_none() {
        if let Some(spec) = resolve_virtual_target(&path) {
            apply_api_open(spec, new_tab, cx);
            return;
        }
    } else if is_virtual_path(&path) {
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_else(|| path.clone());
        apply_api_open(TabSpec { left: dir, select, ..TabSpec::default() }, new_tab, cx);
        return;
    }
    let path = path;
    cx.spawn(async move |cx| {
        let spec = cx
            .background_spawn(async move {
                if let Some(sel) = select {
                    let dir = if path.is_dir() { path } else { path.parent().map(Path::to_path_buf).unwrap_or(path) };
                    TabSpec { left: dir, select: Some(sel), ..TabSpec::default() }
                } else if let Some(resolved) = resolve_target(&path) {
                    resolved
                } else {
                    TabSpec::folder(path)
                }
            })
            .await;
        cx.update(|cx| apply_api_open(spec, new_tab, cx));
    })
    .detach();
}

/// Executes a whitelisted non-destructive command by its keymap ID on the active FolderFox window.
pub fn api_run_command(id: &str, cx: &mut App) -> Result<(), String> {
    let def = crate::keymap::actions()
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| format!("unknown command '{id}'"))?;
    let Some((handle, ws)) = Mains::latest(cx) else {
        return Err("no active FolderFox window".into());
    };
    let action = (def.make)();
    handle
        .update(cx, move |_, window, cx| {
            let _ = ws.update(cx, |ws, cx| {
                let focus = ws.pane().read(cx).focus_handle();
                window.focus(&focus, cx);
            });
            window.dispatch_action(action, cx);
        })
        .map_err(|e| e.to_string())
}

pub(super) fn start_path() -> PathBuf {
    #[cfg(feature = "dev")]
    if let Some(p) = crate::devdata::start_dir() {
        return p;
    }
    // Asked again for every new tab: a folder on the network is looked at once,
    // so a share that stops answering later does not hang the window.
    static NETWORK: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    let arg = crate::instance::arg_path().map(PathBuf::from);
    let dir = match arg {
        Some(p) if fs::is_network(&p) => NETWORK.get_or_init(|| Some(p).filter(|p| p.is_dir())).clone(),
        other => other.filter(|p| p.is_dir()),
    };
    dir.unwrap_or_else(|| PathBuf::from(fs::HOME))
}

/// The UI scale choice: a manual factor, or automatic from the display.
#[derive(Clone, Copy)]
pub struct ScaleMode {
    pub manual: Option<f32>,
    /// What auto would give for the display the window is on now.
    pub auto: f32,
}
impl Global for ScaleMode {}

impl ScaleMode {
    pub fn effective(&self) -> f32 {
        self.manual.unwrap_or(self.auto)
    }
}

pub fn scale_mode(cx: &App) -> ScaleMode {
    cx.try_global::<ScaleMode>().copied().unwrap_or(ScaleMode { manual: None, auto: 1. })
}

pub fn set_scale_mode(mode: ScaleMode, cx: &mut App) {
    cx.set_global(mode);
    apply_ui_scale(mode.effective(), cx);
}

/// Scales fonts (and with them everything sized in rems) and our own
/// pixel sizes (`ui::s`); `UiScale` tells observers the value changed.
pub fn apply_ui_scale(scale: f32, cx: &mut App) {
    crate::ui::set_scale(scale);
    if (crate::pane::ui_scale(cx) - scale).abs() > 0.0001 {
        cx.set_global(crate::pane::UiScale(scale));
    }
    let theme = gpui_kit::component::Theme::global_mut(cx);
    theme.font_size = px(16. * scale);
    theme.mono_font_size = px(13. * scale);
}

pub(super) fn places() -> Vec<Place> {
    let home = Some(PathBuf::from(fs::HOME));
    let candidates = [
        (tr("Главная"), home, Lucide::LayoutDashboard),
        (tr("Домашняя"), dirs::home_dir(), Lucide::User),
        (tr("Рабочий стол"), dirs::desktop_dir(), Lucide::Monitor),
        (tr("Загрузки"), dirs::download_dir(), Lucide::Download),
        (tr("Документы"), dirs::document_dir(), Lucide::FileText),
        (tr("Изображения"), dirs::picture_dir(), Lucide::Image),
        (tr("Музыка"), dirs::audio_dir(), Lucide::Music),
        (tr("Видео"), dirs::video_dir(), Lucide::Video),
        (tr("Недавние"), cfg!(target_os = "linux").then(|| PathBuf::from(crate::recent_files::URI)), Lucide::Clock),
    ];
    candidates
        .into_iter()
        .filter_map(|(label, path, icon)| {
            path.filter(|p| {
                // A network home is listed without asking the server.
                fs::is_network(p)
                    || p.is_dir()
                    || matches!(
                        crate::location::Location::parse(p),
                        crate::location::Location::Home | crate::location::Location::Recent
                    )
            })
            .map(|path| Place { label: label.into(), path, icon })
        })
        .collect()
}
