//! The operations center and ultrawide-window helpers for Workspace.

use super::*;
use crate::settings::General;
use gpui_kit::component::popover::Popover;

/// Finished operations kept in the operations center.
const KEEP_FINISHED: usize = 50;
/// The window counts as ultrawide from this shape and width (logical px) on.
const WIDE_RATIO: f32 = 2.0;
const WIDE_MIN: f32 = 1600.;

fn is_wide(size: Size<Pixels>) -> bool {
    let (w, h) = (f32::from(size.width), f32::from(size.height));
    h > 0. && w >= WIDE_MIN && w / h >= WIDE_RATIO
}

/// Forgets finished operations, the oldest first, until `keep` are left.
fn clear_finished(keep: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut jobs = ops::JOBS.lock().unwrap_or_else(|e| e.into_inner());
    let mut extra = jobs.iter().filter(|j| j.finished.load(Relaxed)).count().saturating_sub(keep);
    jobs.retain(|j| {
        let forget = extra > 0 && j.finished.load(Relaxed);
        extra -= usize::from(forget);
        !forget
    });
}

/// Forgets finished operations that need not be shown any more: in the
/// operations center only those over the limit, in the panel after a moment.
/// Returns `(an operation is running, number of operations, state fingerprint, snapshot)`.
pub(super) fn tidy_jobs(center: bool) -> (bool, usize, u64, Vec<std::sync::Arc<ops::Job>>) {
    use std::sync::atomic::Ordering::Relaxed;
    if center {
        clear_finished(KEEP_FINISHED);
    }
    let mut jobs = ops::JOBS.lock().unwrap_or_else(|e| e.into_inner());
    if !center {
        jobs.retain(|j| {
            let ok = j.error.lock().unwrap_or_else(|e| e.into_inner()).is_none()
                && j.warnings.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
            let expired = j
                .finished_at
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|t| t.elapsed() > std::time::Duration::from_secs(4));
            !(j.finished.load(Relaxed) && ok && expired)
        });
    }
    let running = jobs.iter().any(|j| !j.finished.load(Relaxed));
    let mut fp = jobs.len() as u64;
    for j in jobs.iter() {
        let fin = j.finished.load(Relaxed) as u64;
        let err = j.error.lock().unwrap_or_else(|e| e.into_inner()).is_some() as u64;
        fp = fp.wrapping_mul(31).wrapping_add(j.id.wrapping_mul(4) | (fin << 1) | err);
    }
    let snapshot = jobs.clone();
    (running, jobs.len(), fp, snapshot)
}

impl Workspace {
    // ---- operations ---------------------------------------------------------

    /// The operations button with the progress of the running ones on it.
    pub(super) fn render_ops_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use std::sync::atomic::Ordering::Relaxed;
        let jobs = &self.jobs_snapshot;
        let running: Vec<_> = jobs.iter().filter(|j| !j.finished.load(Relaxed)).collect();
        let failed = jobs.iter().any(|j| j.error.lock().unwrap_or_else(|e| e.into_inner()).is_some());
        let share = running.iter().map(|j| job_share(j)).sum::<f32>() / running.len().max(1) as f32;
        let danger = cx.theme().danger;
        let icon = Icon::new(Lucide::ListChecks).when(failed, |i| i.text_color(danger));
        let ws = cx.entity().downgrade();
        Popover::new("ops-popover")
            .default_open(debug_opens("ops"))
            .anchor(Anchor::TopRight)
            .trigger(
                Button::new("tb-ops")
                    .ghost()
                    .small()
                    .icon(icon)
                    .when(!running.is_empty(), |b| b.label(format!("{}%", (share * 100.) as u32)))
                    .named_tooltip(tr("Файловые операции")),
            )
            .content(move |_, _, cx| ops_center(ws.clone(), cx))
    }

    /// The downloads of the plugins in the status bar; a click lists them.
    pub(super) fn render_downloads_chip(ws: WeakEntity<Workspace>, cx: &App) -> Option<AnyElement> {
        if !General::get(cx).ui.show_downloads {
            return None;
        }
        let now = crate::downloads::running()?;
        let (primary, track) = (cx.theme().primary, cx.theme().border);
        let share = now.share;
        let tab = General::get(cx).ui.downloads_tab;
        let chip = Button::new("status-downloads")
            .outline()
            .xsmall()
            .icon(Icon::new(Lucide::Download).text_color(primary))
            .tooltip(if tab { tr("Открыть вкладку «Загрузки»") } else { tr("Загрузки") })
            .child(now.label())
            .when_some(share, |b, share| {
                b.child(
                    div()
                        .w(crate::ui::s(60.))
                        .h(crate::ui::s(4.))
                        .rounded_full()
                        .bg(track)
                        .child(div().h_full().rounded_full().bg(primary).w(relative(share))),
                )
            });
        Some(if tab {
            chip.on_click(move |_, window, cx| {
                let _ = ws.update(cx, |this, cx| this.on_open_downloads(&OpenDownloads, window, cx));
            })
            .into_any_element()
        } else {
            Popover::new("downloads-popover")
                .anchor(Anchor::BottomRight)
                .trigger(chip)
                .content(move |_, _, cx| ops_center(ws.clone(), cx))
                .into_any_element()
        })
    }

    // ---- ultrawide windows --------------------------------------------------

    /// Opens the preview (and a second pane, when asked for) once the window
    /// becomes ultrawide; closes the preview it opened when that ends.
    pub(super) fn sync_wide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if crate::picker::active() {
            return;
        }
        let (want_preview, want_dual) =
            cx.try_global::<General>().map_or((false, false), |g| (g.wide_preview, g.wide_dual));
        let wide = is_wide(window.viewport_size()) || debug_opens("wide");
        let now = (wide, want_preview, want_dual);
        let before = std::mem::replace(&mut self.wide, now);
        if before == now {
            return;
        }
        // Switched on in the settings: forget that it was closed by hand.
        if before.0 && want_preview && !before.1 {
            self.wide_preview_off = false;
        }
        let show = now.0 && want_preview && !self.wide_preview_off;
        if show && self.preview.is_none() {
            self.flip_preview(window, cx);
            self.wide_preview_open = true;
        } else if !show && std::mem::take(&mut self.wide_preview_open) && self.preview.is_some() {
            self.flip_preview(window, cx);
        }
        if now.0 && want_dual && !(before.0 && before.2) {
            self.open_wide_dual(window, cx);
        }
    }

    /// The second pane of the active tab, when the settings ask for it.
    pub(super) fn open_wide_dual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wide.0 && self.wide.2 && !self.per_pane && self.tabs[self.active].right.is_none() {
            self.on_toggle_dual(&ToggleDual, window, cx);
        }
    }

    /// Navigates the active pane to a finished operation's destination and
    /// puts the cursor on its created item, when known.
    pub(super) fn reveal_job_result(
        &mut self,
        dir: PathBuf,
        name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.pane().clone();
        pane.update(cx, |pane, cx| {
            pane.navigate(dir, window, cx);
            if let Some(name) = name {
                pane.select_name(name);
            }
        });
        self.sync_search_placeholder(window, cx);
        cx.notify();
    }

    /// Extracts the archives selected in the active pane directly into the
    /// local transfer-target pane (honoring a pinned F5/F6 target in 3+ splits).
    pub(crate) fn extract_to_other_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(other) = self.transfer_target_pane() else {
            window.push_notification(tr("Нужны две панели"), cx);
            return;
        };
        let Some(dest) = local_pane_dest(&other, cx) else {
            window.push_notification(tr("Вторая панель не принимает файлы"), cx);
            return;
        };
        let active = self.pane().clone();
        let archives = active.read(cx).selected_paths();
        if archives.is_empty() || !archives.iter().all(|p| archive_file_on_disk(p)) {
            window.push_notification(tr("Выделите архивы на диске"), cx);
            return;
        }
        let label = match archives.as_slice() {
            [one] => fs::display_name(one),
            many => trf("архивов: {}", &[&many.len()]),
        };
        let prefs = General::get(cx).archives;
        let rx = ops::extract_job(archives.clone(), dest.clone(), false, prefs.tidy, None);
        let other = other.downgrade();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update_in(cx, |_, window, cx| {
                let Ok(outcome) = outcome else {
                    window.push_notification(trf("Не удалось распаковать: {}", &[&tr("прервано")]), cx);
                    return;
                };
                let _ = other.update(cx, |pane, cx| {
                    if crate::util::path_eq(&pane.path, &dest) {
                        if let Some(name) = outcome
                            .made
                            .first()
                            .and_then(|p| p.file_name())
                            .map(|n| n.to_string_lossy().into_owned())
                        {
                            pane.select_name(name);
                        }
                        pane.reload(cx);
                    }
                });
                match outcome.failed {
                    None => {
                        window.push_notification(trf("Распаковано: {}", &[&label]), cx);
                    }
                    Some((_, e)) if folderfox_archive::is_cancelled(&e) => {
                        window.push_notification(trf("Распаковка отменена: {}", &[&label]), cx);
                    }
                    Some((at, e)) if fs::archive::is_password_error(&e) => {
                        let rest = archives[at.min(archives.len())..].to_vec();
                        let _ = other.update(cx, |pane, cx| {
                            pane.prompt_archive_password(rest, dest.clone(), false, false, window, cx);
                        });
                    }
                    Some((_, e)) => {
                        window.push_notification(
                            trf("Не удалось распаковать: {}", &[&crate::i18n::say(&e)]),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// Opens the "Create archive" dialog for the active pane's selection with
    /// the local transfer-target pane as the destination folder.
    pub(crate) fn compress_to_other_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(other) = self.transfer_target_pane() else {
            window.push_notification(tr("Нужны две панели"), cx);
            return;
        };
        let Some(dest) = local_pane_dest(&other, cx) else {
            window.push_notification(tr("Вторая панель не принимает файлы"), cx);
            return;
        };
        let active = self.pane().clone();
        let (sources, active_dir) = {
            let pane = active.read(cx);
            (pane.selected_paths(), pane.path.clone())
        };
        if sources.is_empty() {
            window.push_notification(tr("Ничего не выделено"), cx);
            return;
        }
        if !sources.iter().all(|p| {
            crate::location::Location::parse(p).is_on_disk() && !fs::archive::is_inside(p)
        }) {
            window.push_notification(tr("Архив создаётся только из файлов на диске"), cx);
            return;
        }
        let base = match sources.as_slice() {
            [one] if one.is_dir() => fs::display_name(one),
            [one] => one.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            _ => fs::display_name(&active_dir),
        };
        let base = if base.is_empty() { tr("Архив").to_string() } else { base };
        crate::archive_dialog::open(other.downgrade(), dest, sources, base, window, cx);
    }
}

/// Destination folder of `pane` when it shows a local writable folder.
fn local_pane_dest(pane: &Entity<FilePane>, cx: &App) -> Option<PathBuf> {
    let pane = pane.read(cx);
    let ok = matches!(pane.location(), crate::location::Location::Local(_))
        && pane.location().caps().has(crate::location::LocationCaps::PASTE)
        && !fs::archive::is_inside(&pane.path)
        && pane.path.is_dir();
    ok.then(|| pane.path.clone())
}

/// An archive file on disk (not an entry inside another archive).
fn archive_file_on_disk(path: &Path) -> bool {
    crate::location::Location::parse(path).is_on_disk()
        && !fs::archive::is_inside(path)
        && path.is_file()
        && path
            .file_name()
            .is_some_and(|n| fs::archive::is_archive_name(&n.to_string_lossy().to_lowercase()))
}

/// Development aid: FOLDERFOX_DEBUG_OPEN=view|ops starts with that popover
/// open, `wide` treats any window as ultrawide.
pub(super) fn debug_opens(what: &str) -> bool {
    cfg!(debug_assertions) && std::env::var("FOLDERFOX_DEBUG_OPEN").is_ok_and(|v| v == what)
}

/// The running file operations together: how much is done (0..=100), and
/// whether all of them are paused. None: nothing runs.
#[cfg(windows)]
fn jobs_progress(window: u64) -> Option<(u8, bool)> {
    use std::sync::atomic::Ordering::Relaxed;
    let jobs = ops::JOBS.lock().unwrap_or_else(|e| e.into_inner());
    // Each window shows its own jobs (one of unknown origin shows everywhere).
    let running: Vec<_> = jobs
        .iter()
        .filter(|j| !j.finished.load(Relaxed) && j.kind != ops::JobKind::Plugin && (j.window == 0 || j.window == window))
        .collect();
    if running.is_empty() {
        return None;
    }
    let (done, total) = running.iter().fold((0u64, 0u64), |(d, t), j| (d + j.done_bytes.load(Relaxed), t + j.total_bytes.load(Relaxed)));
    let share = if total > 0 { (done.min(total) * 100 / total) as u8 } else { 0 };
    Some((share, running.iter().all(|j| j.paused.load(Relaxed))))
}

/// What the taskbar button of a window shows: file operations first, then
/// downloads. Pure, for the window's look four times a second.
#[cfg(windows)]
fn taskbar_state(jobs: Option<(u8, bool)>, downloads: Option<Option<f32>>) -> folderfox_win::taskbar_progress::ProgressState {
    use folderfox_win::taskbar_progress::ProgressState;
    match (jobs, downloads) {
        (Some((p, true)), _) => ProgressState::Paused { done: u64::from(p.max(1)), total: 100 },
        (Some((p, false)), _) => ProgressState::Normal { done: u64::from(p.max(1)), total: 100 },
        (None, Some(Some(s))) => ProgressState::Normal { done: ((s * 100.) as u64).max(1), total: 100 },
        (None, Some(None)) => ProgressState::Indeterminate,
        (None, None) => ProgressState::None,
    }
}

/// Draws the file operations and downloads on the taskbar button of
/// `window` (its own, not whichever is in front) when `shown`, what is there
/// now, is no longer right.
#[cfg(windows)]
pub(super) fn downloads_on_taskbar(
    shown: &mut Option<folderfox_win::taskbar_progress::ProgressState>,
    window: &Window,
    cx: &App,
) {
    use folderfox_win::taskbar_progress::set_progress;
    let on = General::get(cx).ui.show_downloads;
    let downloads = crate::downloads::running().filter(|_| on).map(|r| r.share);
    let state = taskbar_state(jobs_progress(window.window_handle().window_id().as_u64()), downloads);
    if std::mem::replace(shown, Some(state)) == Some(state) {
        return;
    }
    if let Some(hwnd) = crate::look::hwnd(window) {
        set_progress(hwnd.0 as isize, state);
    }
}

/// Bytes a second of a job, over the last seconds of its work: a look at
/// most every half second, smoothed; `idle` (paused, queued, done) keeps
/// the last speed and does not count the time.
fn job_speed(job: &ops::Job, done: u64, idle: bool) -> f64 {
    let now = std::time::Instant::now();
    let mut rate = job.rate.lock().unwrap_or_else(|e| e.into_inner());
    let Some((at, bytes, speed)) = *rate else {
        *rate = Some((now, done, 0.));
        return 0.;
    };
    if idle {
        *rate = Some((now, done, speed));
        return speed;
    }
    let secs = now.duration_since(at).as_secs_f64();
    if secs < 0.5 {
        return speed;
    }
    let fresh = done.saturating_sub(bytes) as f64 / secs;
    let speed = if speed == 0. { fresh } else { speed * 0.7 + fresh * 0.3 };
    *rate = Some((now, done, speed));
    speed
}

/// How much of a job is done, 0..1.
fn job_share(job: &ops::Job) -> f32 {
    use std::sync::atomic::Ordering::Relaxed;
    let (done, total) = (job.done_bytes.load(Relaxed), job.total_bytes.load(Relaxed));
    let (fd, ft) = (job.done_files.load(Relaxed), job.total_files.load(Relaxed));
    if total > 0 {
        (done as f32 / total as f32).min(1.)
    } else if ft > 0 {
        (fd as f32 / ft as f32).min(1.)
    } else if job.finished.load(Relaxed) {
        1.
    } else {
        0.
    }
}

/// The list in the popover of the operations button.
fn ops_center(ws: WeakEntity<Workspace>, cx: &mut App) -> AnyElement {
    use std::sync::atomic::Ordering::Relaxed;
    let mut jobs: Vec<std::sync::Arc<ops::Job>> = ops::JOBS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // Running ones first, then the newest.
    jobs.reverse();
    jobs.sort_by_key(|j| j.finished.load(Relaxed));
    let any_finished = jobs.iter().any(|j| j.finished.load(Relaxed));
    let show_downloads = crate::downloads_ui::offered(cx);
    let muted = cx.theme().muted_foreground;
    let rows: Vec<AnyElement> = jobs.iter().map(|job| job_row(job, true, ws.clone(), cx)).collect();
    v_flex()
        .w(crate::ui::s(400.))
        .gap_3()
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .child(div().flex_1().text_sm().font_weight(FontWeight::MEDIUM).child(tr("Файловые операции")))
                .when(show_downloads, |d| {
                    let ws = ws.clone();
                    d.child(
                        Button::new("ops-open-downloads")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::Download)
                            .label(tr("Загрузки"))
                            .on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |this, cx| this.on_open_downloads(&OpenDownloads, window, cx));
                            }),
                    )
                })
                .when(any_finished, |d| {
                    d.child(Button::new("ops-clear").ghost().xsmall().label(tr("Убрать завершённые")).on_click(
                        |_, window, _| {
                            clear_finished(0);
                            window.refresh();
                        },
                    ))
                }),
        )
        .map(|d| {
            if rows.is_empty() {
                d.child(div().py_4().text_sm().text_color(muted).text_center().child(tr("Сейчас ничего не выполняется")))
            } else {
                d.child(v_flex().id("ops-list").max_h(crate::ui::s(420.)).overflow_y_scroll().gap_3().pr_2().children(rows))
            }
        })
        .into_any_element()
}

/// Destination folder, item to select (when known) and result path to copy
/// for a finished copy/move/extract/archive operation.
fn job_result_target(job: &ops::Job) -> Option<(PathBuf, Option<String>, PathBuf)> {
    use std::sync::atomic::Ordering::Relaxed;
    if !job.finished.load(Relaxed) {
        return None;
    }
    let valid = match job.kind {
        ops::JobKind::Pack | ops::JobKind::Extract => !job.dest.as_os_str().is_empty(),
        ops::JobKind::Transfer => {
            matches!(job.op, ops::FileOp::Copy | ops::FileOp::Move) && !job.dest.as_os_str().is_empty()
        }
        _ => false,
    };
    if !valid {
        return None;
    }
    let recorded = job.result_path.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let dir = job.dest.clone();
    match job.kind {
        ops::JobKind::Pack => {
            let path = recorded.unwrap_or_else(|| dir.clone());
            let reveal_dir = path.parent().map(Path::to_path_buf).unwrap_or_else(|| dir.clone());
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty());
            Some((reveal_dir, name, path))
        }
        ops::JobKind::Extract | ops::JobKind::Transfer => {
            let name = recorded.as_ref().and_then(|p| {
                let rel = p.strip_prefix(&dir).ok()?;
                let first = rel.components().next()?;
                let s = first.as_os_str().to_string_lossy();
                (!s.is_empty()).then(|| s.into_owned())
            });
            let copy_path = recorded.unwrap_or_else(|| dir.clone());
            Some((dir, name, copy_path))
        }
        _ => None,
    }
}

/// One operation: what it does, its progress and its buttons. `wrap`: the
/// text may take several lines.
pub(super) fn job_row(
    job: &std::sync::Arc<ops::Job>,
    wrap: bool,
    ws: WeakEntity<Workspace>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let (border, muted, primary, danger, warning) = (
        theme.border,
        theme.muted_foreground,
        theme.primary,
        theme.danger,
        theme.warning,
    );
    use std::sync::atomic::Ordering::Relaxed;
    let (done, total) = (job.done_bytes.load(Relaxed), job.total_bytes.load(Relaxed));
    let (fd, ft) = (job.done_files.load(Relaxed), job.total_files.load(Relaxed));
    let finished = job.finished.load(Relaxed);
    let speed = job_speed(job, done, job.paused.load(Relaxed) || job.queued.load(Relaxed) || finished);
    let eta = if speed > 0. && total > done { ((total - done) as f64 / speed) as u64 } else { 0 };
    let error = job.error.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let warnings = job.warnings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let paused = job.paused.load(Relaxed);
    let queued = job.queued.load(Relaxed);
    let title = job.title.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let verb = match (job.kind, job.op) {
        (ops::JobKind::Plugin, _) => title.as_str(),
        (ops::JobKind::Extract, _) => tr("Распаковка"),
        (ops::JobKind::Pack, _) => tr("Архивация"),
        (ops::JobKind::EmptyTrash, _) => tr("Очистка корзины"),
        (ops::JobKind::Restore, _) => tr("Восстановление"),
        (ops::JobKind::Rotate, _) => tr("Поворот"),
        (ops::JobKind::Convert, _) => tr("Конвертация"),
        (ops::JobKind::Delete, ops::FileOp::Recycle) => tr("Перенос в корзину"),
        (_, ops::FileOp::Move) => tr("Перемещение"),
        (_, ops::FileOp::Recycle | ops::FileOp::DeletePermanently) => tr("Удаление"),
        _ => tr("Копирование"),
    };
    let cancelled = job.cancel.load(Relaxed);
    // A cancel is not an error: the job's message for it is "cancelled".
    let error = error.filter(|e| !(cancelled && e.trim() == tr("отменено")));
    let verifying = job.verifying.load(Relaxed);
    let (checked, to_check) = (job.verified.load(Relaxed), job.verify_total.load(Relaxed));
    let asking = job.asking.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let current = job.current.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let place = match job.kind {
        ops::JobKind::Plugin if finished => current.clone(),
        _ => fs::display_name(&job.dest),
    };
    let text = match (&error, finished, queued) {
        // A sign as well as the colour: readable without colours (icon rendered alongside).
        (Some(e), _, _) => format!("{verb} → {}: {e}", place),
        (None, true, _) if cancelled && done > 0 => trf(
            "{} → {}: отменено, сделано {} из {}",
            &[&verb, &place, &fs::format_size(done), &fs::format_size(total)],
        ),
        // No bytes counted says nothing: a same-disk move renames without
        // copying, so files may have moved before the cancel.
        (None, true, _) if cancelled => trf("{} → {}: отменено", &[&verb, &place]),
        (None, false, _) if asking => trf("{} → {}: ждёт решения о конфликте", &[&verb, &place]),
        (None, false, _) if verifying => trf(
            "{} → {} · проверка копии · {} из {}{}",
            &[&verb, &place, &fs::format_size(checked), &fs::format_size(to_check), &if paused { tr(" · пауза") } else { "" }],
        ),
        (None, true, _) => {
            let mut done = match warnings.first() {
                Some(first) => trf(
                    "{} → {}: готово, предупреждений: {}. {}",
                    &[&verb, &place, &warnings.len(), &crate::i18n::say(first)],
                ),
                None => trf("{} → {}: готово", &[&verb, &place]),
            };
            if let Some(took) = job.elapsed_text() {
                done.push_str(" · ");
                done.push_str(&trf("Завершено за {}", &[&took]));
            }
            done
        }
        (None, false, true) if job.kind == ops::JobKind::Plugin => trf("{}: в очереди", &[&verb]),
        (None, false, false) if job.kind == ops::JobKind::Plugin => {
            let size = match (done, total) {
                (0, 0) => String::new(),
                (_, 0) => fs::format_size(done),
                _ => trf("{} из {}", &[&fs::format_size(done), &fs::format_size(total)]),
            };
            let pause = if paused { tr(" · пауза").trim_start_matches(" · ") } else { "" };
            [verb, &size, &current, pause].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ")
        }
        (None, false, true) => trf("{} → {}: в очереди диска…", &[&verb, &fs::display_name(&job.dest)]),
        (None, false, false) if matches!(job.kind, ops::JobKind::Delete | ops::JobKind::EmptyTrash | ops::JobKind::Rotate | ops::JobKind::Convert) => trf(
            "{} · {}/{} · {}{}",
            &[&verb, &fd, &ft, &current, &if paused { tr(" · пауза") } else { "" }],
        ),
        (None, false, false) if job.kind != ops::JobKind::Transfer => trf(
            "{} → {} · {}/{} · {} из {} · {}{}",
            &[
                &verb,
                &fs::display_name(&job.dest),
                &fd,
                &ft,
                &fs::format_size(done),
                &fs::format_size(total),
                &current,
                &if paused { tr(" · пауза") } else { "" },
            ],
        ),
        (None, false, false) => trf("{} → {} · {}/{} · {} из {} · {}/с · ~{}:{}{}", &[&verb, &fs::display_name(&job.dest), &fd, &ft, &fs::format_size(done), &fs::format_size(total), &(fs::format_size(speed as u64)), &(eta / 60), &format!("{:02}", eta % 60), &if paused { tr(" · пауза") } else { "" }]),
    };
    // A cancelled job shows what it really did (no full bar); the copy
    // check its own share.
    let frac = if verifying && to_check > 0 {
        (checked as f32 / to_check as f32).min(1.)
    } else if finished && cancelled {
        if total > 0 { (done as f32 / total as f32).min(1.) } else { 0. }
    } else {
        job_share(job)
    };
    let neutral = finished && cancelled && error.is_none();
    let (j1, j2, j3) = (job.clone(), job.clone(), job.clone());
    let job_id = job.id;
    let result_target = if finished { job_result_target(job) } else { None };
    let skipped_total = job.skipped_count.load(Relaxed);
    let skipped_names = job.skipped_names.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let warning_list = if finished && (skipped_total > 0 || !warnings.is_empty()) {
        let mut list = v_flex()
            .mt_0p5()
            .gap_0p5()
            .pl_1()
            .border_l_2()
            .border_color(border)
            .text_color(muted);
        if skipped_total > 0 {
            let shown = skipped_names.len().min(4);
            let extra = skipped_total.saturating_sub(shown);
            list = list.child(div().text_color(warning).child(trf("Пропущено: {}", &[&skipped_total])));
            for item in skipped_names.iter().take(4) {
                list = list.child(div().truncate().child(format!("• {item}")));
            }
            if extra > 0 {
                list = list.child(div().truncate().child(trf("… и ещё {}", &[&extra])));
            }
        }
        if !warnings.is_empty() {
            let extra = warnings.len().saturating_sub(4);
            for item in warnings.iter().take(4) {
                list = list.child(div().truncate().child(format!("• {}", crate::i18n::say(item))));
            }
            if extra > 0 {
                list = list.child(div().truncate().child(trf("… и ещё {}", &[&extra])));
            }
        }
        Some(list.into_any_element())
    } else {
        None
    };
    let partial_note = (finished && fd > 0 && (cancelled || error.is_some()))
        .then(|| tr("Частичная операция"));
    let action_buttons = result_target.as_ref().map(|(dir, name, path)| {
        let reveal_ws = ws.clone();
        let reveal_dir = dir.clone();
        let reveal_name = name.clone();
        let copy_path = path.to_string_lossy().into_owned();
        h_flex()
            .gap_1()
            .mt_0p5()
            .child(
                Button::new(("job-reveal", job_id as usize))
                    .xsmall()
                    .ghost()
                    .icon(Lucide::Folder)
                    .label(format!("{} {}", tr("Показать"), tr("Результат").to_lowercase()))
                    .on_click(move |_, window, cx| {
                        let _ = reveal_ws.update(cx, |ws, cx| {
                            ws.reveal_job_result(
                                reveal_dir.clone(),
                                reveal_name.clone(),
                                window,
                                cx,
                            );
                        });
                    }),
            )
            .child(
                Button::new(("job-copy-path", job_id as usize))
                    .xsmall()
                    .ghost()
                    .icon(Lucide::Link)
                    .label(tr("Копировать путь"))
                    .on_click(move |_, window, cx| {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(copy_path.clone()));
                        window.push_notification(tr("Путь скопирован"), cx);
                    }),
            )
            .into_any_element()
    });
    h_flex()
        .gap_2()
        .text_xs()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .map(|d| {
                    let color = if error.is_some() { danger } else { muted };
                    // A running one keeps two lines, its name and its numbers:
                    // wrapped, the row grew and shrank with the speed.
                    match text.split_once(" · ").filter(|_| wrap && error.is_none() && !finished) {
                        Some((head, tail)) => d
                            .child(div().truncate().text_color(color).child(head.to_string()))
                            .child(div().truncate().text_color(color).child(tail.to_string())),
                        None if error.is_some() => d.child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .text_color(color)
                                .child(Icon::new(Lucide::TriangleAlert).size_3p5().flex_shrink_0().text_color(danger))
                                .child(div().flex_1().min_w_0().when(!wrap, |d| d.truncate()).child(text)),
                        ),
                        None => d.child(div().when(!wrap, |d| d.truncate()).text_color(color).child(text)),
                    }
                })
                .when(!job.source_label.is_empty() && !job.dest_label.is_empty(), |d| {
                    d.child(
                        div()
                            .truncate()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{} → {}", job.source_label, job.dest_label)),
                    )
                })
                .child(
                    div().h(crate::ui::s(3.)).w_full().rounded_full().bg(border).child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(if error.is_some() { danger } else if neutral || verifying { muted } else { primary })
                            .w(relative(frac)),
                    ),
                )
                .when_some(partial_note, |d, note| {
                    d.child(div().mt_0p5().text_color(warning).child(note))
                })
                .when_some(warning_list, |d, list| d.child(list))
                .when_some(action_buttons, |d, buttons| d.child(buttons)),
        )
        .when(!finished, |d| {
            d.child(
                Button::new(("job-pause", job.id as usize))
                    .xsmall()
                    .ghost()
                    .icon(if paused { IconName::Play } else { IconName::Pause })
                    .named_tooltip(if paused { tr("Продолжить") } else { tr("Пауза") })
                    .on_click(move |_, _, _| {
                        let p = j1.paused.load(Relaxed);
                        j1.set_paused(!p);
                    }),
            )
            .child(
                Button::new(("job-cancel", job.id as usize))
                    .xsmall()
                    .ghost()
                    .icon(IconName::Close)
                    .named_tooltip(tr("Отмена"))
                    .on_click(move |_, _, _| j2.request_cancel()),
            )
        })
        .when(finished, |d| {
            d.child(
                Button::new(("job-close", job.id as usize))
                    .xsmall()
                    .ghost()
                    .icon(IconName::Close)
                    .named_tooltip(tr("Закрыть"))
                    .on_click(move |_, _, _| {
                        ops::JOBS.lock().unwrap_or_else(|e| e.into_inner()).retain(|j| j.id != j3.id)
                    }),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::is_wide;
    use gpui_kit::{px, size};

    #[test]
    fn ultrawide_is_about_shape_and_width() {
        let wide = |w: f32, h: f32| is_wide(size(px(w), px(h)));
        assert!(wide(3440., 1392.) && wide(2560., 1032.));
        assert!(!wide(1920., 1032.) && !wide(2560., 1392.));
        assert!(!wide(1200., 500.) && !wide(0., 0.));
    }
}
