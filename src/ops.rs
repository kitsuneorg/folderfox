//! Shell integration: open with the default app, copy/move/delete through the
//! Windows shell (native progress, conflict dialogs, Recycle Bin), and the file
//! clipboard in Explorer's format (CF_HDROP + "Preferred DropEffect"), so
//! copy/paste works both ways between FolderFox and Explorer.

use crate::i18n::tr;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileOp {
    Copy,
    Move,
    Recycle,
    DeletePermanently,
}

fn open_temp_dir(key_a: &str, key_b: &str) -> PathBuf {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key_a.as_bytes().iter().chain(b"\0").chain(key_b.as_bytes().iter()) {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    let base = dirs::cache_dir()
        .map(|d| d.join("FolderFox").join("open"))
        .unwrap_or_else(|| std::env::temp_dir().join(format!("folderfox-open-{}", std::process::id())));
    base.join(format!("{h:016x}"))
}

/// A new folder in `base` for the copy of a file from a phone. The copies of
/// earlier opens go, except those that were edited: they stay where they are,
/// a program may still have them open. So do those younger than `keep`.
#[cfg(any(windows, test))]
fn new_copy_dir(base: &Path, keep: std::time::Duration) -> std::io::Result<PathBuf> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    fn clear(dir: &Path) {
        for item in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let is_file = item.file_type().is_ok_and(|t| t.is_file());
            if is_file && !crate::cloud_vfs::is_stamp(&item.file_name().to_string_lossy()) {
                crate::cloud_vfs::discard_copy(&item.path());
            }
        }
    }
    // Older versions put the copy right here.
    clear(base);
    for item in std::fs::read_dir(base).into_iter().flatten().flatten() {
        let young = item.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age < keep));
        if !young && item.file_type().is_ok_and(|t| t.is_dir()) {
            clear(&item.path());
            let _ = std::fs::remove_dir(item.path());
        }
    }
    std::fs::create_dir_all(base)?;
    loop {
        let dir = base.join(format!("{}-{}", std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            // Edits left by an earlier run that had the same process number.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

pub fn open(path: &Path) -> Result<(), String> {
    open_with(path, imp::open)
}

/// Opens `path` off the window's thread and tells the user if it fails; the
/// file joins the recent files only once its program has started.
pub fn open_reporting(path: PathBuf, window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
    open_all_reporting(vec![path], window, cx);
}

/// Cap concurrent bulk file-open launches so opening dozens of files never floods threads/processes.
const MAX_CONCURRENT_OPENS: usize = 6;

enum OpenOutcome {
    Done,
    Failed(String),
    #[cfg(not(windows))]
    Running {
        rx: futures::channel::oneshot::Receiver<Result<(), String>>,
        recent: Option<PathBuf>,
    },
}

/// Resolve cloud items and open files off the window thread with bounded
/// concurrency. Both initial launch failures and (on Linux) late `xdg-open`
/// completions stream immediately without waiting on slow cloud downloads or
/// long-lived applications, while coalescing burst errors into one notification.
pub fn open_all_reporting(paths: Vec<PathBuf>, window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
    use futures::StreamExt as _;
    use gpui_kit::component::WindowExt as _;
    let total = paths.len();
    let bg = cx.background_executor().clone();
    let (err_tx, mut err_rx) = futures::channel::mpsc::unbounded::<Vec<(String, String)>>();
    bg.spawn({
        let bg = bg.clone();
        async move {
            run_open_batch(
                paths,
                MAX_CONCURRENT_OPENS,
                std::time::Duration::from_millis(350),
                |path| async move { open_for_report(&path).await },
                move |d| bg.timer(d),
                |p| crate::recent_files::add(&p),
                |msgs| {
                    let _ = err_tx.unbounded_send(msgs);
                },
            )
            .await;
        }
    })
    .detach();
    window
        .spawn(cx, async move |cx| {
            let mut failed_so_far = 0usize;
            while let Some(failed) = err_rx.next().await {
                failed_so_far += failed.len();
                if let Some(msg) = open_failures_message_with_count(&failed, failed_so_far, total) {
                    let _ = cx.update(|window, cx| window.push_notification(msg, cx));
                }
            }
        })
        .detach();
}

/// Streams bounded-concurrency launches together with late opener outcomes:
/// - Immediate and late errors coalesce over `debounce` and flush via `on_batch`
///   without blocking on slow cloud downloads or long-lived apps.
/// - Clean late exits invoke `on_success(path)` immediately.
async fn run_open_batch<OpenFn, OpenFut, TimerFn, TimerFut, SuccessFn, BatchFn>(
    paths: Vec<PathBuf>,
    max_concurrent: usize,
    debounce: std::time::Duration,
    open_one: OpenFn,
    make_timer: TimerFn,
    mut on_success: SuccessFn,
    mut on_batch: BatchFn,
) where
    OpenFn: Fn(PathBuf) -> OpenFut,
    OpenFut: std::future::Future<Output = OpenOutcome>,
    TimerFn: Fn(std::time::Duration) -> TimerFut,
    TimerFut: std::future::Future<Output = ()>,
    SuccessFn: FnMut(PathBuf),
    BatchFn: FnMut(Vec<(String, String)>),
{
    use futures::future::{Either, select};
    #[cfg(not(windows))]
    use futures::stream::FuturesUnordered;
    use futures::stream::StreamExt as _;

    #[cfg(windows)]
    let _ = &mut on_success;

    let mut launches = std::pin::pin!(
        futures::stream::iter(paths.into_iter().enumerate())
            .map(|(idx, path)| {
                let name = crate::fs::display_name(&path);
                let fut = open_one(path);
                async move { (idx, name, fut.await) }
            })
            .buffer_unordered(max_concurrent.max(1))
    );
    let mut launches_done = false;

    #[cfg(not(windows))]
    let mut late_pending: FuturesUnordered<_> = FuturesUnordered::new();

    let mut batch: Vec<(usize, String, String)> = Vec::new();
    let mut flush_timer: Option<std::pin::Pin<Box<TimerFut>>> = None;

    let flush = |batch: &mut Vec<(usize, String, String)>, on_batch: &mut BatchFn| {
        if batch.is_empty() {
            return;
        }
        batch.sort_by_key(|(idx, _, _)| *idx);
        let msgs: Vec<(String, String)> = batch.drain(..).map(|(_, n, e)| (n, e)).collect();
        on_batch(msgs);
    };

    enum Event {
        Launch(Option<(usize, String, OpenOutcome)>),
        #[cfg(not(windows))]
        Late(Option<(usize, String, Option<PathBuf>, Result<Result<(), String>, futures::channel::oneshot::Canceled>)>),
        Timer,
    }

    loop {
        #[cfg(not(windows))]
        let has_late = !late_pending.is_empty();
        #[cfg(windows)]
        let has_late = false;

        if launches_done && !has_late {
            flush(&mut batch, &mut on_batch);
            break;
        }

        let event = {
            let next_work = async {
                #[cfg(not(windows))]
                {
                    if !launches_done && has_late {
                        match select(launches.next(), late_pending.next()).await {
                            Either::Left((item, _)) => Event::Launch(item),
                            Either::Right((item, _)) => Event::Late(item),
                        }
                    } else if !launches_done {
                        Event::Launch(launches.next().await)
                    } else {
                        Event::Late(late_pending.next().await)
                    }
                }
                #[cfg(windows)]
                {
                    Event::Launch(launches.next().await)
                }
            };
            if let Some(timer) = flush_timer.as_mut() {
                match select(std::pin::pin!(next_work), timer.as_mut()).await {
                    Either::Left((ev, _)) => ev,
                    Either::Right(((), _)) => Event::Timer,
                }
            } else {
                next_work.await
            }
        };

        match event {
            Event::Timer => {
                flush_timer = None;
                flush(&mut batch, &mut on_batch);
            }
            Event::Launch(None) => {
                launches_done = true;
            }
            Event::Launch(Some((idx, name, outcome))) => match outcome {
                OpenOutcome::Done => {}
                OpenOutcome::Failed(e) => {
                    batch.push((idx, name, e));
                    if flush_timer.is_none() {
                        flush_timer = Some(Box::pin(make_timer(debounce)));
                    }
                }
                #[cfg(not(windows))]
                OpenOutcome::Running { rx, recent } => {
                    late_pending.push(async move { (idx, name, recent, rx.await) });
                }
            },
            #[cfg(not(windows))]
            Event::Late(None) => {}
            #[cfg(not(windows))]
            Event::Late(Some((idx, name, recent, res))) => match res {
                Ok(Ok(())) => {
                    if let Some(p) = recent {
                        on_success(p);
                    }
                }
                Ok(Err(e)) => {
                    batch.push((idx, name, e));
                    if flush_timer.is_none() {
                        flush_timer = Some(Box::pin(make_timer(debounce)));
                    }
                }
                Err(_) => {}
            },
        }
    }
}

async fn open_for_report(path: &Path) -> OpenOutcome {
    let local = if crate::cloud_vfs::is_cloud(path) {
        match cloud_fetch_job(path.to_path_buf()).await {
            Ok(Ok(local)) => local,
            Ok(Err(e)) if e == tr("отменено") => return OpenOutcome::Done,
            Ok(Err(e)) => return OpenOutcome::Failed(e),
            Err(e) => return OpenOutcome::Failed(e.to_string()),
        }
    } else {
        path.to_path_buf()
    };
    // Run blocking OS shell/archive open off the async executor on every platform
    // (bounded by MAX_CONCURRENT_OPENS in `run_open_batch`).
    let (tx, rx) = futures::channel::oneshot::channel();
    if let Err(e) = std::thread::Builder::new().spawn(move || {
        #[cfg(windows)]
        let outcome = match open_with(&local, imp::open_wait) {
            Ok(()) => OpenOutcome::Done,
            Err(e) => OpenOutcome::Failed(e),
        };
        #[cfg(not(windows))]
        let outcome = open_with_late(&local);
        let _ = tx.send(outcome);
    }) {
        return OpenOutcome::Failed(e.to_string());
    }
    match rx.await {
        Ok(outcome) => outcome,
        Err(e) => OpenOutcome::Failed(e.to_string()),
    }
}

static OPEN_ARC_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static OPEN_ARC_CACHE: std::sync::Mutex<Option<std::collections::HashMap<(String, String), (PathBuf, u64, Option<std::time::SystemTime>)>>> =
    std::sync::Mutex::new(None);

/// Resolves archive members into a private temp folder, returning `(local_path, from_archive)`.
/// Reuses an existing extracted file only when it is completely unmodified; otherwise extracts
/// into a fresh unique directory so edits saved by an external editor are never erased.
fn prepare_open_target(path: &Path) -> Result<(PathBuf, bool), String> {
    if let Some((arc, inner)) = crate::fs::archive::split(path).filter(|(_, i)| !i.is_empty()) {
        let key = (arc.to_string_lossy().into_owned(), inner.clone());
        if let Some((cached, len, mtime)) = OPEN_ARC_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|m| m.get(&key).cloned())
            && let Ok(meta) = std::fs::symlink_metadata(&cached)
            && meta.is_file()
            && meta.len() == len
            && meta.modified().ok() == mtime
        {
            return Ok((cached, true));
        }
        let seq = OPEN_ARC_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = open_temp_dir(&key.0, &key.1).join(format!("{}-{seq}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let out = crate::fs::archive::extract(&arc, &inner, &dir)?;
        if let Ok(meta) = std::fs::symlink_metadata(&out) {
            let mut g = OPEN_ARC_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let map = g.get_or_insert_with(std::collections::HashMap::new);
            if map.len() > 256 {
                map.clear();
            }
            map.insert(key, (out.clone(), meta.len(), meta.modified().ok()));
        }
        return Ok((out, true));
    }
    Ok((path.to_path_buf(), false))
}

#[cfg(not(windows))]
fn open_with_late(path: &Path) -> OpenOutcome {
    let (target, from_archive) = match prepare_open_target(path) {
        Ok(v) => v,
        Err(e) => return OpenOutcome::Failed(e),
    };
    let recent = (!from_archive).then(|| path.to_path_buf());
    match imp::open_wait_or_watch(&target) {
        OpenOutcome::Done => {
            if let Some(p) = recent {
                crate::recent_files::add(&p);
            }
            OpenOutcome::Done
        }
        OpenOutcome::Running { rx, .. } => OpenOutcome::Running { rx, recent },
        OpenOutcome::Failed(e) => OpenOutcome::Failed(e),
    }
}

/// What the user is told about files that did not open out of `total`
/// (with `failed_total` carrying the cumulative failure count across streamed batches).
fn open_failures_message_with_count(failed: &[(String, String)], failed_total: usize, total: usize) -> Option<String> {
    use crate::i18n::{say, trf};
    let (name, e) = failed.first()?;
    Some(if total == 1 {
        trf("Не удалось открыть {}: {}", &[name, &say(e)])
    } else {
        trf("Не открыто {} из {}. {}: {}", &[&failed_total, &total, name, &say(e)])
    })
}

#[cfg(test)]
fn open_failures_message(failed: &[(String, String)], total: usize) -> Option<String> {
    open_failures_message_with_count(failed, failed.len(), total)
}

fn open_with(path: &Path, open: fn(&Path) -> Result<(), String>) -> Result<(), String> {
    let (target, from_archive) = prepare_open_target(path)?;
    open(&target)?;
    if !from_archive {
        crate::recent_files::add(path);
    }
    Ok(())
}

/// Runs a shell file operation on a background thread. The shell shows its own
/// progress and conflict dialogs; the folder watcher picks up the result.
/// The returned receiver yields the outcome; a cancel in the shell's own
/// dialog counts as success.
pub fn run(
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: Option<PathBuf>,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    run_for_window(crate::ui::active_window(), op, sources, dest)
}

/// Copies one relative file path (`rel_path`, forward-slash separated) from
/// `src_root` into `dest_root` inside the disk queue worker, checking every
/// path component against symlinks/reparse points right before directory
/// creation and file write.
pub fn copy_relative_for_window(
    win: u64,
    src_root: PathBuf,
    dest_root: PathBuf,
    rel_path: String,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let (done_tx, done_rx) = futures::channel::oneshot::channel();
        let mut dest_dir = dest_root.clone();
        let parts: Vec<&str> = rel_path.split('/').collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            dest_dir.push(part);
        }
        queue::start_relative_copy_job(win, src_root, dest_root.clone(), rel_path, done_tx);
        let result = futures::executor::block_on(done_rx);
        let touched = Touched { dirs: vec![dest_root, dest_dir], trees: Vec::new() };
        note_touched(touched.clone());
        if let Ok(res) = result {
            let _ = tx.send(res);
        }
        crate::folder_sizes::after_operation(&touched.dirs, &touched.trees);
    });
    rx
}

/// Like [`run`], tagging the job and its resulting Undo record with an explicit
/// `window_id` instead of reading the process-global active window fallback.
pub fn run_for_window(
    win: u64,
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: Option<PathBuf>,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    // Debug trace on stderr: the operation, its paths and the outcome.
    let desc = std::env::var_os("FOLDERFOX_DEBUG").map(|_| format!("{op:?} {sources:?} -> {dest:?}"));
    if let Some(desc) = &desc {
        crate::debug_log!("op start: {desc}");
    }
    let count = sources.len();
    let (tx, rx) = futures::channel::oneshot::channel();
    // Move routing (archive/FS checks) and Touched deduplication off the GPUI thread.
    std::thread::spawn(move || {
        let touched = Touched::of(op, &sources, dest.as_deref());
        let inner = queue::with_window(win, || run_inner(op, sources, dest));
        let result = futures::executor::block_on(inner);
        // Also after an error or a cancel: part of the work may be done.
        note_touched(touched.clone());
        if let Ok(result) = result {
            if let Some(desc) = &desc {
                crate::debug_log!("op done: {desc}: {result:?}");
            }
            crate::report::note(format!("{op:?}, {count} items: {}", result.as_ref().err().map_or("done".into(), |e| crate::report::cause(e))));
            let _ = tx.send(result);
        }
        crate::folder_sizes::after_operation(&touched.dirs, &touched.trees);
    });
    rx
}

/// What a finished operation changed, so that every pane showing it can read
/// it again: folder watchers do not see archives and are unreliable on
/// network drives.
#[derive(Clone, Debug, Default)]
pub struct Touched {
    /// Folders (also inside archives) whose direct items changed.
    dirs: Vec<PathBuf>,
    /// Items written into the destination: folders may have been merged.
    trees: Vec<PathBuf>,
}

impl Touched {
    fn of(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> Self {
        let mut t = Touched::default();
        if op != FileOp::Copy {
            let mut seen = std::collections::HashSet::with_capacity(sources.len().min(64));
            for p in sources.iter().filter_map(|s| s.parent()) {
                if seen.insert(p) {
                    t.dirs.push(p.to_path_buf());
                }
            }
        }
        if let Some(d) = dest {
            t.dirs.push(d.to_path_buf());
            t.trees.extend(sources.iter().filter_map(|s| s.file_name()).map(|n| d.join(n)));
        }
        t
    }

    /// Every folder whose contents changed.
    pub fn folders(&self) -> Vec<PathBuf> {
        self.dirs.iter().chain(&self.trees).cloned().collect()
    }

    /// Whether a pane showing `dir` has to be read again.
    pub fn affects(&self, dir: &Path) -> bool {
        self.dirs.iter().any(|d| crate::util::path_eq(d, dir))
            || self.trees.iter().any(|t| crate::util::path_starts_with(dir, t))
    }
}

/// Finished operations by number; each window remembers the last one it saw.
static TOUCHED: std::sync::Mutex<(u64, std::collections::VecDeque<(u64, Touched)>)> =
    std::sync::Mutex::new((0, std::collections::VecDeque::new()));
const TOUCHED_KEEP: usize = 64;

/// Folders changed by something else than `run` (the Recycle Bin).
pub fn note_changed_dirs(dirs: Vec<PathBuf>) {
    note_touched(Touched { dirs, trees: Vec::new() });
}

fn note_touched(t: Touched) {
    let mut log = TOUCHED.lock().unwrap_or_else(|e| e.into_inner());
    log.0 += 1;
    let n = log.0;
    log.1.push_back((n, t));
    if log.1.len() > TOUCHED_KEEP {
        log.1.pop_front();
    }
}

/// Operations finished after number `seen`, which is moved to the newest.
pub fn touched_since(seen: &mut u64) -> Vec<Touched> {
    let log = TOUCHED.lock().unwrap_or_else(|e| e.into_inner());
    let from = std::mem::replace(seen, log.0);
    log.1.iter().filter(|(n, _)| *n > from).map(|(_, t)| t.clone()).collect()
}

fn run_inner(
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: Option<PathBuf>,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    if sources.is_empty() {
        let _ = tx.send(Ok(()));
        return rx;
    }
    // Cloud accounts: copies and moves are jobs, deletes go to the service.
    if sources.iter().chain(dest.as_ref()).any(|p| crate::cloud_vfs::is_cloud(p)) {
        match crate::cloud_vfs::precheck(op, &sources, dest.as_deref()) {
            Err(e) => {
                let _ = tx.send(Err(e));
            }
            Ok(false) => {
                let _ = tx.send(Ok(()));
            }
            Ok(true) => match (op, dest) {
                (FileOp::Copy | FileOp::Move, Some(d)) => start_job(op, sources, d, tx),
                _ => return queue::start_cloud_delete_job(sources),
            },
        }
        return rx;
    }
    // Virtual app pages, Recent, Trash, and GVfs URIs are not real copy targets:
    // writing there would land relative to the working directory.
    let bad_endpoint = |p: &Path| {
        let loc = crate::location::Location::parse(p);
        loc.is_page()
            || matches!(
                loc,
                crate::location::Location::Trash
                    | crate::location::Location::Recent
                    | crate::location::Location::Gvfs { .. }
            )
    };
    if dest.as_ref().is_some_and(|d| bad_endpoint(d)) || sources.iter().any(|s| bad_endpoint(s)) {
        let _ = tx.send(Err(tr("сюда нельзя копировать: это не папка").into()));
        return rx;
    }
    // Archives: copying out extracts; copying in adds (zip and tar only),
    // also straight from another archive. A move in either direction is a
    // copy: putting a file into an archive keeps the original, and taking
    // one out never changes the archive. Only a delete inside rewrites it.
    let from_archive = sources.iter().any(|p| crate::fs::archive::is_inside(p));
    let into_archive = dest.as_ref().is_some_and(|d| crate::fs::archive::split(d).is_some() && !d.is_dir());
    let op = if (from_archive || into_archive) && op == FileOp::Move { FileOp::Copy } else { op };
    if into_archive {
        let Some((arc, _)) = dest.as_ref().and_then(|d| crate::fs::archive::split(d)) else {
            let _ = tx.send(Err(tr("сюда нельзя копировать: это не папка").into()));
            return rx;
        };
        if !crate::fs::archive::writable(&arc) {
            let _ = tx.send(Err(tr("в архив этого формата добавлять нельзя: только zip и tar").into()));
            return rx;
        }
        if sources.iter().any(|s| crate::util::path_starts_with(&arc, s)) {
            let _ = tx.send(Err(tr("нельзя добавить архив в самого себя").into()));
            return rx;
        }
        // A job of the progress panel: bytes, pause and cancel like any copy.
        start_archive_job(op, sources, dest.unwrap_or_default(), tx);
        return rx;
    }
    if from_archive {
        // Archive entries have no Recycle Bin; only explicit DeletePermanently
        // (confirmed by the user) may rewrite an archive to remove entries.
        if op == FileOp::Recycle {
            let _ = tx.send(Err(tr("Из архива нельзя удалить в корзину").into()));
            return rx;
        }
        // Deleting inside an archive rewrites it, which only zip and tar
        // allow; copying out works for every format.
        if op != FileOp::Copy
            && !sources.iter().all(|s| crate::fs::archive::split(s).is_some_and(|(arc, _)| crate::fs::archive::writable(&arc)))
        {
            let _ = tx.send(Err(tr("архив этого формата открыт только для чтения: из него можно лишь копировать").into()));
            return rx;
        }
        // A delete has no destination: the job is shown against the archive.
        let dest = dest.or_else(|| sources.first().and_then(|s| crate::fs::archive::split(s)).map(|(arc, _)| arc));
        start_archive_job(op, sources, dest.unwrap_or_default(), tx);
        return rx;
    }
    let shell = sources
        .iter()
        .chain(dest.as_ref())
        .any(|p| matches!(crate::location::Location::parse(p), crate::location::Location::Shell(_)));
    if let (FileOp::Copy | FileOp::Move, Some(d)) = (op, &dest) {
        // A folder into itself or one of its subfolders would scramble it.
        if sources.iter().any(|s| crate::util::path_starts_with(d, s)) {
            let _ = tx.send(Err(tr("нельзя копировать или перемещать папку в саму себя").into()));
            return rx;
        }
        // Moving into the folder the items are already in does nothing.
        if op == FileOp::Move
            && sources.iter().all(|s| s.parent().is_some_and(|p| crate::util::path_eq(p, d)))
        {
            let _ = tx.send(Ok(()));
            return rx;
        }
    }
    // Copies and moves go through FolderFox's own progress panel; local paths
    // use the native copy worker, while phones (MTP) use IFileOperation with a
    // progress sink and preflight safety checks.
    if let (FileOp::Copy | FileOp::Move, Some(dest)) = (op, &dest) {
        if shell {
            queue::start_shell_transfer_job(op, sources, dest.clone(), tx);
        } else {
            start_job(op, sources, dest.clone(), tx);
        }
        return rx;
    }
    // Plain deletes and trashing are jobs too (progress, pause, cancel); the
    // shell path (phones) keeps the shell's own dialog. Protected-path validation
    // runs inside the background worker so mass deletes never stall the UI thread.
    if !shell && matches!(op, FileOp::Recycle | FileOp::DeletePermanently) {
        return queue::start_delete_job(op, sources);
    }
    std::thread::spawn(move || {
        if op == FileOp::DeletePermanently
            && let Some(bad) = sources.iter().find(|p| is_protected_delete_target(p))
        {
            let _ = tx.send(Err(crate::i18n::trf(
                "Запрещено безвозвратное удаление системного каталога: {}",
                &[&bad.display()],
            )));
            return;
        }
        let _watch_guard = if matches!(op, FileOp::Recycle | FileOp::DeletePermanently | FileOp::Move) {
            Some(crate::pane::suspend_watches_under(&sources))
        } else {
            None
        };
        let result = if shell {
            imp::shell_op(op, &sources, dest.as_deref())
        } else {
            imp::file_op(op, &sources, dest.as_deref())
        };
        if let Err(e) = &result {
            crate::debug_log!("file operation {op:?} failed: {e:?}");
        }
        let _ = tx.send(result);
    });
    rx
}

/// Rejects filesystem roots, critical OS directories and the user's home root
/// from irreversible recursive deletion (`Shift+Del`).
pub(crate) fn is_protected_delete_target(path: &Path) -> bool {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if resolved.parent().is_none() {
        return true;
    }
    if let Some(home) = dirs::home_dir() {
        let home_c = std::fs::canonicalize(&home).unwrap_or(home);
        if crate::util::path_eq(&resolved, &home_c) {
            return true;
        }
    }
    #[cfg(windows)]
    {
        let s = resolved.to_string_lossy();
        let sys_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        if is_protected_windows_path(&s, &sys_drive) {
            return true;
        }
    }
    #[cfg(not(windows))]
    {
        const PROTECTED: &[&str] = &[
            "/", "/bin", "/boot", "/dev", "/etc", "/home", "/lib", "/lib64",
            "/opt", "/proc", "/root", "/run", "/sbin", "/srv", "/sys", "/tmp", "/usr", "/var",
        ];
        if let Some(s) = resolved.to_str() {
            let trimmed = if s.len() > 1 { s.trim_end_matches('/') } else { s };
            if PROTECTED.contains(&trimmed) {
                return true;
            }
        }
    }
    false
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn is_protected_windows_path(raw: &str, sys_drive: &str) -> bool {
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let norm = stripped
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    if norm.len() <= 2 && norm.ends_with(':') {
        return true;
    }
    let drive = sys_drive.trim_end_matches(['\\', '/']).to_ascii_lowercase();
    for sub in ["\\windows", "\\program files", "\\program files (x86)", "\\users", "\\programdata"] {
        if norm == format!("{drive}{sub}") {
            return true;
        }
    }
    false
}

/// Moves `paths` to the system Trash / Recycle Bin synchronously.
pub fn trash_paths(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let _watch_guard = crate::pane::suspend_watches_under(paths);
    imp::file_op(FileOp::Recycle, paths, None)
}

/// A free "name (копия).ext" next to `path`.
pub(crate) fn unique_sibling(path: &Path) -> PathBuf {
    let dir = path.parent().unwrap_or(Path::new(""));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (&name[..], ""),
    };
    (1..)
        .map(|n| {
            let suffix = crate::i18n::copy_suffix(n);
            dir.join(format!("{stem}{suffix}{ext}"))
        })
        .find(|p| std::fs::symlink_metadata(p).is_err())
        .unwrap()
}

/// Renames an item that only exists in the shell namespace (MTP).
pub fn shell_rename(item: &Path, name: &str) -> std::io::Result<()> {
    imp::shell_rename(item, name).map_err(std::io::Error::other)
}

/// Creates a folder in a shell namespace folder (MTP).
pub fn shell_new_folder(parent: &Path, name: &str) -> std::io::Result<()> {
    imp::shell_new_folder(parent, name).map_err(std::io::Error::other)
}

const MTP_SCAN_MAX_ENTRIES: usize = 200_000;
const MTP_SCAN_MAX_DEPTH: usize = 64;

/// Checks whether an MTP destination reports enough free space for `required` bytes.
/// When the device does not report free space (`None`), the transfer is allowed to proceed.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn check_mtp_space(required: u64, free: Option<u64>) -> Result<(), String> {
    if let Some(avail) = free
        && required > avail
    {
        return Err(tr("Недостаточно места на устройстве").into());
    }
    Ok(())
}

/// Computes `(total_bytes, total_files)` for local (non-shell) source paths with a bounded
/// recursive walk, stopping early if `cancel` is set.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn scan_local_source_totals(
    sources: &[PathBuf],
    cancel: &std::sync::atomic::AtomicBool,
) -> (u64, u64) {
    let mut total_bytes = 0u64;
    let mut total_files = 0u64;
    let mut visited = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = sources
        .iter()
        .filter(|p| !matches!(crate::location::Location::parse(p), crate::location::Location::Shell(_)))
        .map(|p| (p.clone(), 0))
        .collect();
    while let Some((path, depth)) = stack.pop() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) || visited >= MTP_SCAN_MAX_ENTRIES {
            break;
        }
        visited += 1;
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_file() {
            total_bytes = total_bytes.saturating_add(meta.len());
            total_files = total_files.saturating_add(1);
        } else if meta.is_dir() && !meta.file_type().is_symlink() && depth < MTP_SCAN_MAX_DEPTH {
            if let Ok(rd) = std::fs::read_dir(&path) {
                for entry in rd.flatten() {
                    if cancel.load(std::sync::atomic::Ordering::Relaxed)
                        || visited + stack.len() >= MTP_SCAN_MAX_ENTRIES
                    {
                        break;
                    }
                    stack.push((entry.path(), depth + 1));
                }
            }
        }
    }
    (total_bytes, total_files)
}

/// Maps `IFileOperationProgressSink::UpdateProgress(work_total, work_sofar)` into
/// `(done_bytes, total_bytes)` for `Job`, scaling against `known_total_bytes` when known.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn map_shell_progress(
    known_total_bytes: u64,
    work_total: u32,
    work_sofar: u32,
) -> Option<(u64, u64)> {
    if work_total == 0 {
        return None;
    }
    let clamped = work_sofar.min(work_total) as u128;
    let total_u = work_total as u128;
    if known_total_bytes > 0 {
        let done = ((known_total_bytes as u128) * clamped / total_u) as u64;
        Some((done.min(known_total_bytes), known_total_bytes))
    } else {
        Some((clamped as u64, work_total as u64))
    }
}

/// Tracks the item currently being written during a shell/MTP transfer so that
/// newly created partial items can be cleaned up on abort/failure without ever
/// deleting pre-existing destination files.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) struct MtpPartialTracker<T> {
    in_flight: Option<(T, bool)>,
    cleanup: Vec<T>,
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
impl<T> Default for MtpPartialTracker<T> {
    fn default() -> Self {
        Self { in_flight: None, cleanup: Vec::new() }
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
impl<T> MtpPartialTracker<T> {
    /// Records the start of a copy/move item. `existed_before` must be `true`
    /// whenever the destination item already existed or its existence could not be confirmed.
    pub(crate) fn on_pre_item(&mut self, target: T, existed_before: bool) {
        self.in_flight = Some((target, existed_before));
    }

    /// Records completion of the current item. When `!succeeded` and the item did not
    /// exist beforehand, queues `newly_created` (or the pre-recorded target) for cleanup.
    pub(crate) fn on_post_item(&mut self, succeeded: bool, newly_created: Option<T>) {
        if let Some((fallback, existed_before)) = self.in_flight.take()
            && !succeeded
            && !existed_before
        {
            self.cleanup.push(newly_created.unwrap_or(fallback));
        }
    }

    /// Finishes tracking after `PerformOperations()` returns. When `aborted` is true and
    /// an item was still in flight without pre-existing, it is also queued for cleanup.
    pub(crate) fn finish(&mut self, aborted: bool) -> Vec<T> {
        if aborted
            && let Some((fallback, existed_before)) = self.in_flight.take()
            && !existed_before
        {
            self.cleanup.push(fallback);
        } else {
            self.in_flight = None;
        }
        std::mem::take(&mut self.cleanup)
    }
}

/// Opens a terminal in `dir`. `custom` is the user's command from settings:
/// "{dir}" is replaced by the folder, otherwise the folder is appended.
/// Windows: Windows Terminal, else cmd; Linux: $TERMINAL and the usual terminals.
pub fn open_terminal(dir: &Path, custom: Option<&str>) -> Result<(), String> {
    use std::process::Command;
    #[cfg(not(windows))]
    use std::process::Stdio;
    let spawn = |mut c: Command| -> bool {
        c.current_dir(dir);
        // Null stdio only on unix: a console program on Windows (cmd /K) exits without a stdin.
        #[cfg(not(windows))]
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        match c.spawn() {
            Ok(mut child) => {
                // Reap the child so it does not stay a zombie.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                true
            }
            Err(_) => false,
        }
    };
    if let Some(preset) = custom.and_then(|c| c.strip_prefix("preset:")) {
        // Programs that take the folder from where they are started.
        let mut c = Command::new(preset);
        if preset.to_ascii_lowercase().starts_with("powershell") || preset.to_ascii_lowercase().starts_with("pwsh") {
            c.arg("-NoExit");
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            c.creation_flags(0x0000_0010); // CREATE_NEW_CONSOLE
        }
        return if spawn(c) { Ok(()) } else { Err(crate::i18n::trf("не удалось запустить: {}", &[&preset])) };
    }
    if let Some(custom) = custom.map(str::trim).filter(|c| !c.is_empty()) {
        let parts = split_command(custom);
        let dir_s = dir.to_string_lossy().into_owned();
        let has_placeholder = parts.iter().any(|p| p.contains("{dir}"));
        let mut args: Vec<String> = parts.iter().map(|p| p.replace("{dir}", &dir_s)).collect();
        if args.is_empty() {
            return Err(tr("пустая команда терминала").into());
        }
        if !has_placeholder {
            args.push(dir_s);
        }
        let mut c = Command::new(&args[0]);
        c.args(&args[1..]);
        return if spawn(c) {
            Ok(())
        } else {
            Err(crate::i18n::trf("не удалось запустить: {}", &[&args[0]]))
        };
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let mut wt = Command::new("wt.exe");
        wt.arg("-d").arg(dir);
        if spawn(wt) {
            return Ok(());
        }
        let mut cmd = Command::new("cmd.exe");
        cmd.arg("/K").creation_flags(0x0000_0010); // CREATE_NEW_CONSOLE
        if spawn(cmd) { Ok(()) } else { Err(tr("не удалось запустить терминал").into()) }
    }
    #[cfg(not(windows))]
    {
        let dir_s = dir.to_string_lossy().into_owned();
        let mut candidates: Vec<(String, Vec<String>)> = Vec::new();
        if let Some(t) = std::env::var("TERMINAL").ok().filter(|t| !t.trim().is_empty()) {
            candidates.push((t, vec![]));
        }
        let with = |name: &str, args: &[&str]| {
            let mut v: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            if !args.is_empty() {
                v.push(dir_s.clone());
            }
            (name.to_string(), v)
        };
        candidates.push(with("kitty", &["--directory"]));
        candidates.push(with("foot", &["--working-directory"]));
        candidates.push(with("alacritty", &["--working-directory"]));
        candidates.push(with("wezterm", &["start", "--cwd"]));
        candidates.push(with("ghostty", &["--working-directory"]));
        candidates.push(with("rio", &["--working-dir"]));
        candidates.push(with("konsole", &["--workdir"]));
        candidates.push(with("kgx", &["--working-directory"]));
        candidates.push(with("gnome-terminal", &["--working-directory"]));
        candidates.push(with("ptyxis", &["--new-window", "--working-directory"]));
        candidates.push(with("xfce4-terminal", &["--working-directory"]));
        candidates.push(with("tilix", &["--working-directory"]));
        candidates.push(with("terminator", &["--working-directory"]));
        candidates.push(with("mate-terminal", &["--working-directory"]));
        candidates.push(with("lxterminal", &["--working-directory"]));
        for t in ["x-terminal-emulator", "xterm"] {
            candidates.push((t.into(), vec![]));
        }
        for (term, args) in candidates {
            let mut c = Command::new(&term);
            c.args(&args);
            if spawn(c) {
                return Ok(());
            }
        }
        Err(tr("не найден терминал (задайте его в настройках или $TERMINAL)").into())
    }
}

/// Splits a command line on spaces, honouring double quotes.
pub(crate) fn split_command(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
    for ch in s.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------------- links

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(windows, allow(dead_code))]
pub enum LinkKind {
    Symbolic,
    Hard,
    Reflink,
}

/// Link kinds that can be made for these sources in `dest_dir` (hard links
/// and reflinks need the same filesystem and plain files; reflinks also a
/// filesystem that supports them; Windows: symbolic and hard only).
pub fn link_kinds(sources: &[PathBuf], dest_dir: &Path) -> Vec<LinkKind> {
    let mut kinds = vec![LinkKind::Symbolic];
    if sources.is_empty() || !crate::location::Location::parse(dest_dir).is_on_disk() {
        return Vec::new();
    }
    let all_files = sources
        .iter()
        .all(|s| std::fs::symlink_metadata(s).is_ok_and(|m| m.file_type().is_file()));
    if all_files && sources.iter().all(|s| same_device(s, dest_dir)) {
        kinds.push(LinkKind::Hard);
        #[cfg(target_os = "linux")]
        if reflink_fs(dest_dir) {
            kinds.push(LinkKind::Reflink);
        }
    }
    kinds
}

#[cfg(unix)]
fn same_device(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

#[cfg(windows)]
fn same_device(a: &Path, b: &Path) -> bool {
    let root = |p: &Path| p.components().next().map(|c| c.as_os_str().to_string_lossy().to_lowercase());
    root(a).is_some() && root(a) == root(b)
}

/// True when the filesystem at `dir` supports FICLONE (btrfs, xfs, ...).
#[cfg(target_os = "linux")]
fn reflink_fs(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return false };
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return false;
    }
    const BTRFS: u32 = 0x9123683E;
    const XFS: u32 = 0x58465342;
    const BCACHEFS: u32 = 0xCA451A4E;
    const OCFS2: u32 = 0x7461636f;
    let t = st.f_type as u32;
    t == BTRFS || t == XFS || t == BCACHEFS || t == OCFS2
}

/// Creates a link to every source in `dest_dir`, named like the source, or
/// "name (ссылка)" / "name (ссылка 2)" when that is taken.
pub fn make_links(
    kind: LinkKind,
    sources: Vec<PathBuf>,
    dest_dir: PathBuf,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(make_links_sync(kind, &sources, &dest_dir));
    });
    rx
}

fn link_target(dest: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let first = dest.join(name);
    if std::fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let name = name.to_string_lossy();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (&name[..], ""),
    };
    (1..)
        .map(|n| {
            let word = tr("ссылка");
            let suffix = if n == 1 { format!(" ({word})") } else { format!(" ({word} {n})") };
            dest.join(format!("{stem}{suffix}{ext}"))
        })
        .find(|p| std::fs::symlink_metadata(p).is_err())
        .unwrap()
}

fn make_links_sync(kind: LinkKind, sources: &[PathBuf], dest_dir: &Path) -> Result<(), String> {
    if !crate::location::Location::parse(dest_dir).is_on_disk() {
        return Err(tr("сюда нельзя создать ссылку: это не папка").into());
    }
    for src in sources {
        let name = src.file_name().ok_or_else(|| tr("неверное имя").to_string())?;
        let target = link_target(dest_dir, name);
        let abs = if src.is_absolute() { src.clone() } else { std::env::current_dir().map(|c| c.join(src)).unwrap_or(src.clone()) };
        let res: std::io::Result<()> = match kind {
            LinkKind::Symbolic => symlink(&abs, &target),
            LinkKind::Hard => std::fs::hard_link(&abs, &target),
            LinkKind::Reflink => reflink(&abs, &target),
        };
        res.map_err(|e| format!("{}: {e}", src.display()))?;
    }
    Ok(())
}

#[cfg(unix)]
fn symlink(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(src, dst)
}

#[cfg(windows)]
fn symlink(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        std::os::windows::fs::symlink_dir(src, dst)
    } else {
        std::os::windows::fs::symlink_file(src, dst)
    }
}

#[cfg(target_os = "linux")]
fn reflink(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let from = std::fs::File::open(src)?;
    let to = std::fs::OpenOptions::new().write(true).create_new(true).open(dst)?;
    // FICLONE = _IOW(0x94, 9, int)
    const FICLONE: libc::c_ulong = 0x4004_9409;
    let rc = unsafe { libc::ioctl(to.as_raw_fd(), FICLONE as _, from.as_raw_fd()) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        drop(to);
        let _ = std::fs::remove_file(dst);
        return Err(err);
    }
    if let Ok(m) = std::fs::metadata(src) {
        let _ = std::fs::set_permissions(dst, m.permissions());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn reflink(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("reflink is not supported here"))
}

/// Target of a `.lnk` shortcut, if it can be resolved.
pub fn resolve_shortcut(path: &Path) -> Option<PathBuf> {
    imp::resolve_shortcut(path)
}

/// The share window of Windows for one file.
pub fn share(files: &[PathBuf]) -> Result<(), String> {
    match files {
        [one] if one.is_file() => shell_verb(one, "Windows.ModernShare"),
        _ => Err(tr("Окно Windows принимает один файл за раз").to_string()),
    }
}

/// Runs a context menu verb of the shell on `path` ("runas" = run as
/// administrator, "pintostartscreen" = pin to Start). Windows only; blocks
/// until the shell took the request (a UAC prompt is shown by the system).
pub fn shell_verb(path: &Path, verb: &str) -> Result<(), String> {
    imp::shell_verb(path, verb)
}

/// What "Open file location" goes to: the target of a shortcut or link,
/// otherwise the item itself. Returns the folder to open and the name to select.
pub fn location_of(path: &Path) -> Option<(PathBuf, String)> {
    let is_lnk = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
    let target = if cfg!(windows) && is_lnk {
        resolve_shortcut(path)?
    } else if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        let t = std::fs::read_link(path).ok()?;
        if t.is_absolute() { t } else { path.parent()?.join(t) }
    } else {
        path.to_path_buf()
    };
    let parent = target.parent()?.to_path_buf();
    let name = target.file_name()?.to_string_lossy().into_owned();
    Some((parent, name))
}

/// What a drop does, Explorer style: Shift moves, Ctrl copies, otherwise move
/// within the same drive and copy across drives. None when nothing would
/// happen (dropping into the folder the items are already in, or a folder
/// into itself). Delegates to [`crate::location::transfer_plan`] so hints and
/// execution can never disagree.
#[allow(dead_code)]
pub fn drop_op(sources: &[PathBuf], dest: &Path, shift: bool, ctrl: bool) -> Option<FileOp> {
    let dest_loc = crate::location::Location::parse(dest);
    let dest_is_archive_row = matches!(dest_loc, crate::location::Location::Local(_))
        && crate::fs::archive::is_archive_name(&crate::fs::display_name(dest).to_lowercase());
    crate::location::transfer_plan(
        None,
        sources,
        dest,
        &dest_loc,
        crate::location::TransferMods { shift, ctrl },
        dest_is_archive_row,
    )
    .ok()
    .map(crate::location::TransferPlan::to_file_op)
}

/// Unix: same `st_dev` (one stat each); an unreadable path counts as another volume.
/// Drag-move planning uses cached mount lookups (`location::same_drive_fast`) instead.
#[cfg(unix)]
#[allow(dead_code)]
pub(crate) fn same_volume(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::symlink_metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
#[allow(dead_code)]
pub(crate) fn same_volume(a: &Path, b: &Path) -> bool {
    let root = |p: &Path| {
        p.components().next().map(|c| c.as_os_str().to_string_lossy().to_lowercase())
    };
    root(a) == root(b)
}

/// Puts files on the system clipboard. `cut` marks them to be moved on paste.
pub fn clipboard_set(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    // Cloud items live in FolderFox's own clipboard: the system one cannot carry them.
    if paths.iter().any(|p| crate::cloud_vfs::is_cloud(p)) {
        crate::cloud_vfs::clip_set(paths, cut);
        return Ok(());
    }
    crate::cloud_vfs::clip_clear();
    imp::clipboard_set(paths, cut)
}

/// `file:///a%20b` URI of a path (used by the Linux clipboard helper).
#[cfg(target_os = "linux")]
pub(crate) fn uri_encode(path: &Path) -> String {
    imp::uri_encode(path)
}

/// Test-only clipboard override so headless tests never depend on the host
/// clipboard or its helper tools.
#[cfg(test)]
static TEST_CLIPBOARD: std::sync::Mutex<Option<(Vec<PathBuf>, bool)>> = std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_clipboard_for_test(paths: &[PathBuf], cut: bool) {
    *TEST_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = Some((paths.to_vec(), cut));
}

#[cfg(test)]
pub(crate) fn clear_clipboard_for_test() {
    *TEST_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Drops the in-process clipboard state (after a cut was pasted).
pub fn clipboard_forget() {
    #[cfg(test)]
    {
        *TEST_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    crate::cloud_vfs::clip_clear();
    imp::clipboard_forget()
}

/// Reads files from the system clipboard; the flag is true for a cut.
pub fn clipboard_get() -> Option<(Vec<PathBuf>, bool)> {
    #[cfg(test)]
    if let Some(entry) = TEST_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Some(entry);
    }
    imp::clipboard_get()
}

/// Pastes virtual clipboard files (Outlook, WinZip, RDP) or clipboard text/image
/// directly into `dest` when no regular `CF_HDROP` files are on the clipboard.
/// Gives what was written and an error per file that was not.
pub fn paste_virtual_or_content(dest: &Path) -> Result<(Vec<PathBuf>, Vec<String>), String> {
    // Text and images are not uploaded to a cloud from the clipboard.
    if crate::cloud_vfs::is_cloud(dest) {
        return Ok(Default::default());
    }
    #[cfg(windows)]
    {
        if folderfox_win::vfiles::has_virtual_files() {
            return folderfox_win::vfiles::paste_virtual_files(dest);
        }
        folderfox_win::vfiles::paste_text_or_image_as_file(dest, tr("Изображение из буфера"), tr("Текст из буфера"))
            .map(|opt| (opt.into_iter().collect(), Vec::new()))
    }
    #[cfg(not(windows))]
    {
        imp::paste_content_as_file(dest).map(|written| (written, Vec::new()))
    }
}

// ---------------------------------------------------------------- copy queue

#[path = "ops_queue.rs"]
mod queue;
#[path = "ops_mv.rs"]
mod mv;
pub use queue::{
    Conflict, ExtractOutcome, JOBS, Job, JobKind, configure_queue, empty_trash_job,
    finish_plugin_job, has_active_jobs, has_waiting_user_job, plugin_job, run_task_job,
};
pub(crate) use queue::{acquire_activity, has_background_activity};
#[cfg(windows)]
pub(crate) use queue::bin_item_paths;
use queue::{start_archive_job, start_fetch_job, start_job};

#[cfg(test)]
thread_local! {
    /// Tests: the last rename of [`move_across`] fails as if the name was taken.
    pub(crate) static FAIL_FINAL_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Why [`move_across`] failed, and where the item is now when it is no
/// longer at `from` (left in its hidden folder, or at the target).
#[derive(Debug, PartialEq)]
pub struct Across {
    pub message: String,
    pub now_at: Option<PathBuf>,
}

impl Across {
    fn just(message: impl Into<String>) -> Self {
        Self { message: message.into(), now_at: None }
    }
}

/// Moves `from` to the free path `to` on another file system: copy, then
/// delete, as a move job does, without a panel. For undo, where a rename
/// cannot cross volumes. A job keeps the name, so for another one ("keep
/// both" gave it "a (2)") it moves into a hidden folder next to `to` first
/// and is renamed there; if that rename fails, the error says where it is.
pub fn move_across(from: &Path, to: &Path) -> Result<(), Across> {
    let (Some(dir), Some(name)) = (to.parent(), to.file_name()) else {
        return Err(Across::just(tr("плохое имя")));
    };
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(Across::just(crate::i18n::trf("Уже существует: {}", &[&crate::fs::display_name(to)])));
    }
    if from.file_name() != Some(name) {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let stage = dir.join(format!(
            ".folderfox-undo-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let Some(own) = from.file_name() else {
            return Err(Across::just(tr("плохое имя")));
        };
        std::fs::create_dir(&stage).map_err(|e| Across::just(format!("{}: {e}", stage.display())))?;
        let staged = stage.join(own);
        if let Err(e) = move_across(from, &staged) {
            let _ = std::fs::remove_dir(&stage);
            return Err(e);
        }
        // Same file system now: atomic no-replace rename so a file created
        // concurrently at `to` is never overwritten.
        #[cfg(test)]
        let forced_fail = FAIL_FINAL_RENAME.with(|f| f.get());
        #[cfg(not(test))]
        let forced_fail = false;
        let renamed = if forced_fail {
            Err(crate::i18n::trf("Уже существует: {}", &[&crate::fs::display_name(to)]))
        } else {
            folderfox_core::fsmove::rename_no_replace(&staged, to).map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    crate::i18n::trf("Уже существует: {}", &[&crate::fs::display_name(to)])
                } else {
                    format!("{}: {e}", to.display())
                }
            })
        };
        if let Err(message) = renamed {
            return Err(Across { message, now_at: Some(staged) });
        }
        let _ = std::fs::remove_dir(&stage);
        return Ok(());
    }
    let sources = [from.to_path_buf()];
    let job = queue::new_job(FileOp::Move, &sources, dir.to_path_buf());
    // Nothing may ask: no one sees this job.
    *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Skip);
    let moved = queue::run_job_undo_into(&job, &sources, dir, &mut Default::default());
    // Only NotFound proves the source actually moved away (PermissionDenied etc. do not).
    let gone = matches!(std::fs::symlink_metadata(from), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    let now_at = (gone && std::fs::symlink_metadata(to).is_ok()).then(|| to.to_path_buf());
    match moved {
        Err(message) => Err(Across { message, now_at }),
        Ok(_) if !gone => Err(Across::just(crate::i18n::trf("Не удалось вернуть {}", &[&crate::fs::display_name(from)]))),
        Ok(_) => Ok(()),
    }
}

/// Downloads a cloud file into the cache as a progress-panel job; the
/// receiver yields the local copy.
pub fn cloud_fetch_job(path: PathBuf) -> futures::channel::oneshot::Receiver<Result<PathBuf, String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    start_fetch_job(path, tx);
    rx
}

/// Unpacks `archives` into `dest` as a progress-panel job with pause and cancel.
/// `subfolder`: each into a folder of its own; `tidy`: only those with several
/// items at the top.
pub fn extract_job(
    archives: Vec<PathBuf>,
    dest: PathBuf,
    subfolder: bool,
    tidy: bool,
    password: Option<String>,
) -> futures::channel::oneshot::Receiver<ExtractOutcome> {
    let (tx, rx) = futures::channel::oneshot::channel();
    queue::start_extract_job(archives, dest, subfolder, tidy, password, tx);
    rx
}

/// Packs `sources` into the archive `arc` as a progress-panel job (cancel stops it).
pub fn pack_job(
    arc: PathBuf,
    sources: Vec<PathBuf>,
    how: crate::fs::archive::Packing,
) -> futures::channel::oneshot::Receiver<Result<PathBuf, String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    queue::start_pack_job(arc, sources, how, tx);
    rx
}
#[cfg(windows)]
use queue::FAST_RECYCLE;
#[cfg(test)]
use queue::{DiskScheduler, new_job, run_job_undo};


#[cfg(windows)]
mod imp {
    use super::FileOp;
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use crate::i18n::{tr, trf};
use std::path::{Path, PathBuf};
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard,
        RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::Foundation::GlobalFree;
    use windows::Win32::System::Memory::{
        GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows::Win32::System::Ole::CF_HDROP;
    use windows::Win32::UI::Shell::{
        DROPFILES, DragQueryFileW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_WANTNUKEWARNING,
        HDROP, ShellExecuteW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};

    const DROPEFFECT_COPY: u32 = 1;
    const DROPEFFECT_MOVE: u32 = 2;
    const DROPEFFECT_LINK: u32 = 4;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    /// Paths joined by NUL and terminated by a double NUL, as the shell expects.
    fn multi_wide(paths: &[PathBuf]) -> Vec<u16> {
        let mut out = Vec::new();
        for p in paths {
            out.extend(p.as_os_str().encode_wide());
            out.push(0);
        }
        out.push(0);
        out
    }

    /// "name (копия).ext", "name (копия 2).ext"... next to `path`.
    pub fn unique_name(path: &Path) -> PathBuf {
        super::unique_sibling(path)
    }

    fn shell_item(path: &Path) -> Result<windows::Win32::UI::Shell::IShellItem, String> {
        use windows::Win32::UI::Shell::SHCreateItemFromIDList;
        let _com = crate::winutil::ComGuard::sta();
        let raw = crate::fs::shell_pidl(path).map_err(|e| e.to_string())?;
        let pidl = unsafe { crate::winutil::OwnedPidl::from_raw(raw) }.ok_or_else(|| "null pidl".to_string())?;
        unsafe { SHCreateItemFromIDList(pidl.as_const()) }.map_err(|e| e.message())
    }

    const HRESULT_ERROR_CANCELLED: u32 = 0x8007_04C7;
    const HRESULT_E_ABORT: u32 = 0x8000_4004;

    /// Checks whether an MTP destination item is read-only before starting `IFileOperation`.
    fn check_mtp_writable(item: &windows::Win32::UI::Shell::IShellItem) -> Result<(), String> {
        use windows::Win32::System::SystemServices::{SFGAO_FLAGS, SFGAO_READONLY};
        if let Ok(attrs) = unsafe { item.GetAttributes(SFGAO_READONLY) }
            && (attrs & SFGAO_READONLY) != SFGAO_FLAGS(0)
        {
            return Err(tr("Устройство доступно только для чтения").into());
        }
        Ok(())
    }

    /// Walks up `dest`'s shell parent chain until a storage root reports `PKEY_FreeSpace`.
    fn query_mtp_free_space(dest: &windows::Win32::UI::Shell::IShellItem) -> Option<u64> {
        use windows::Win32::Storage::EnhancedStorage::PKEY_FreeSpace;
        use windows::Win32::UI::Shell::{IShellItem2, SICHINT_CANONICAL};
        use windows::core::Interface as _;
        let mut cur = dest.clone();
        for _ in 0..32 {
            if let Ok(item2) = cur.cast::<IShellItem2>()
                && let Ok(free) = unsafe { item2.GetUInt64(&PKEY_FreeSpace) }
            {
                return Some(free);
            }
            let Ok(parent) = (unsafe { cur.GetParent() }) else {
                break;
            };
            if unsafe { cur.Compare(&parent, SICHINT_CANONICAL.0 as u32) } == Ok(0) {
                break;
            }
            cur = parent;
        }
        None
    }

    fn shell_item_display_name(item: &windows::Win32::UI::Shell::IShellItem) -> Option<String> {
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::SIGDN_NORMALDISPLAY;
        unsafe {
            let pwstr = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
            let s = pwstr.to_string().ok();
            CoTaskMemFree(Some(pwstr.0 as *const _));
            s
        }
    }

    /// Checks whether `name` already exists inside `folder`.
    /// Returns `Some(true)` if found, `Some(false)` only when confirmed absent,
    /// and `None` if the shell folder does not support probing.
    fn shell_child_exists(folder: &windows::Win32::UI::Shell::IShellItem, name: &str) -> Option<bool> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::{BHID_SFObject, IShellFolder};
        let sf: IShellFolder = unsafe { folder.BindToHandler(None, &BHID_SFObject) }.ok()?;
        let wname: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let mut pidl = std::ptr::null_mut();
        match unsafe {
            sf.ParseDisplayName(
                HWND::default(),
                None,
                PCWSTR(wname.as_ptr()),
                None,
                &mut pidl,
                std::ptr::null_mut(),
            )
        } {
            Ok(()) => {
                if !pidl.is_null() {
                    unsafe { CoTaskMemFree(Some(pidl as *const _)) };
                }
                Some(true)
            }
            Err(e) if matches!(e.code().0 as u32, 0x8007_0002 | 0x8007_0003) => Some(false),
            Err(_) => None,
        }
    }

    fn resolve_shell_child(
        folder: &windows::Win32::UI::Shell::IShellItem,
        name: &str,
    ) -> Option<windows::Win32::UI::Shell::IShellItem> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::{BHID_SFObject, IShellFolder, IShellItem, SHCreateItemWithParent};
        let sf: IShellFolder = unsafe { folder.BindToHandler(None, &BHID_SFObject) }.ok()?;
        let wname: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let mut pidl = std::ptr::null_mut();
        unsafe {
            sf.ParseDisplayName(
                HWND::default(),
                None,
                PCWSTR(wname.as_ptr()),
                None,
                &mut pidl,
                std::ptr::null_mut(),
            )
        }
        .ok()?;
        if pidl.is_null() {
            return None;
        }
        let item: Option<IShellItem> = unsafe { SHCreateItemWithParent(None, &sf, pidl as *const _) }.ok();
        unsafe { CoTaskMemFree(Some(pidl as *const _)) };
        item
    }

    #[derive(Clone)]
    struct PartialTarget {
        item: Option<windows_core::AgileReference<windows::Win32::UI::Shell::IShellItem>>,
        dest_folder: Option<windows_core::AgileReference<windows::Win32::UI::Shell::IShellItem>>,
        name: Option<String>,
    }

    impl PartialTarget {
        fn resolve(self) -> Option<windows::Win32::UI::Shell::IShellItem> {
            if let Some(item) = self.item
                && let Ok(resolved) = item.resolve()
            {
                return Some(resolved);
            }
            let folder = self.dest_folder?.resolve().ok()?;
            let name = self.name?;
            resolve_shell_child(&folder, &name)
        }
    }

    /// Best-effort silent deletion of newly created partial MTP items left behind after abort/cancel.
    fn cleanup_partial_shell_items(targets: Vec<PartialTarget>) {
        use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
        use windows::Win32::UI::Shell::{
            FILEOPERATION_FLAGS, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FileOperation, IFileOperation,
        };
        let items: Vec<_> = targets.into_iter().filter_map(PartialTarget::resolve).collect();
        if items.is_empty() {
            return;
        }
        unsafe {
            let Ok(op): windows::core::Result<IFileOperation> =
                CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
            else {
                return;
            };
            let _ = op.SetOperationFlags(FILEOPERATION_FLAGS(
                FOF_SILENT.0 | FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0,
            ));
            for item in &items {
                let _ = op.DeleteItem(item, None);
            }
            let _ = op.PerformOperations();
        }
    }

    #[windows_core::implement(windows::Win32::UI::Shell::IFileOperationProgressSink)]
    struct ShellProgressSink {
        job: std::sync::Arc<super::Job>,
        known_total_bytes: u64,
        tracker: std::sync::Mutex<super::MtpPartialTracker<PartialTarget>>,
    }

    impl ShellProgressSink {
        fn check_cancel(&self) -> windows_core::Result<()> {
            if self.job.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(windows::Win32::Foundation::E_ABORT.into());
            }
            Ok(())
        }

        fn on_pre_transfer(
            &self,
            dwflags: u32,
            psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            psznewname: &PCWSTR,
        ) -> windows_core::Result<()> {
            use windows::Win32::UI::Shell::TSF_OVERWRITE_EXIST;
            self.check_cancel()?;
            let explicit_name = if !psznewname.is_null() {
                unsafe { psznewname.to_string().ok() }.filter(|s| !s.is_empty())
            } else {
                None
            };
            let item_name = psiitem.as_ref().and_then(shell_item_display_name);
            let target_name = explicit_name.or(item_name);
            if let Some(ref name) = target_name {
                *self.job.current.lock().unwrap_or_else(|e| e.into_inner()) = name.clone();
            }
            let overwrite_flag = (dwflags & TSF_OVERWRITE_EXIST.0 as u32) != 0;
            let existed_before = if overwrite_flag {
                true
            } else if let (Some(folder), Some(name)) = (psidestinationfolder.as_ref(), target_name.as_deref()) {
                // Only treat as new when confirmed absent; unknown defaults to true (never delete pre-existing).
                shell_child_exists(folder, name).unwrap_or(true)
            } else {
                true
            };
            let target = PartialTarget {
                item: None,
                dest_folder: psidestinationfolder
                    .as_ref()
                    .and_then(|f| windows_core::AgileReference::new(f).ok()),
                name: target_name,
            };
            self.tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_pre_item(target, existed_before);
            Ok(())
        }

        fn on_post_transfer(
            &self,
            hr: windows_core::HRESULT,
            psinewlycreated: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        ) -> windows_core::Result<()> {
            let ok = hr.is_ok();
            if ok {
                self.job.done_files.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let created = psinewlycreated
                .as_ref()
                .and_then(|item| windows_core::AgileReference::new(item).ok())
                .map(|item| PartialTarget { item: Some(item), dest_folder: None, name: None });
            self.tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_post_item(ok, created);
            Ok(())
        }
    }

    impl windows::Win32::UI::Shell::IFileOperationProgressSink_Impl for ShellProgressSink_Impl {
        fn StartOperations(&self) -> windows_core::Result<()> {
            self.check_cancel()
        }

        fn FinishOperations(&self, _hrresult: windows_core::HRESULT) -> windows_core::Result<()> {
            Ok(())
        }

        fn PreRenameItem(
            &self,
            _dwflags: u32,
            _psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            _psznewname: &PCWSTR,
        ) -> windows_core::Result<()> {
            Ok(())
        }

        fn PostRenameItem(
            &self,
            _dwflags: u32,
            _psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            _psznewname: &PCWSTR,
            _hrrename: windows_core::HRESULT,
            _psinewlycreated: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        ) -> windows_core::Result<()> {
            Ok(())
        }

        fn PreMoveItem(
            &self,
            dwflags: u32,
            psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            psznewname: &PCWSTR,
        ) -> windows_core::Result<()> {
            self.on_pre_transfer(dwflags, psiitem, psidestinationfolder, psznewname)
        }

        fn PostMoveItem(
            &self,
            _dwflags: u32,
            _psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            _psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            _psznewname: &PCWSTR,
            hrmove: windows_core::HRESULT,
            psinewlycreated: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        ) -> windows_core::Result<()> {
            self.on_post_transfer(hrmove, psinewlycreated)
        }

        fn PreCopyItem(
            &self,
            dwflags: u32,
            psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            psznewname: &PCWSTR,
        ) -> windows_core::Result<()> {
            self.on_pre_transfer(dwflags, psiitem, psidestinationfolder, psznewname)
        }

        fn PostCopyItem(
            &self,
            _dwflags: u32,
            _psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            _psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            _psznewname: &PCWSTR,
            hrcopy: windows_core::HRESULT,
            psinewlycreated: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        ) -> windows_core::Result<()> {
            self.on_post_transfer(hrcopy, psinewlycreated)
        }

        fn PreDeleteItem(
            &self,
            _dwflags: u32,
            _psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        ) -> windows_core::Result<()> {
            Ok(())
        }

        fn PostDeleteItem(
            &self,
            _dwflags: u32,
            _psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            _hrdelete: windows_core::HRESULT,
            _psinewlycreated: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        ) -> windows_core::Result<()> {
            Ok(())
        }

        fn PreNewItem(
            &self,
            _dwflags: u32,
            _psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            _psznewname: &PCWSTR,
        ) -> windows_core::Result<()> {
            Ok(())
        }

        fn PostNewItem(
            &self,
            _dwflags: u32,
            _psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
            _psznewname: &PCWSTR,
            _psztemplatename: &PCWSTR,
            _dwfileattributes: u32,
            _hrnew: windows_core::HRESULT,
            _psinewitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        ) -> windows_core::Result<()> {
            Ok(())
        }

        fn UpdateProgress(&self, iworktotal: u32, iworksofar: u32) -> windows_core::Result<()> {
            self.check_cancel()?;
            if let Some((done, total)) =
                super::map_shell_progress(self.known_total_bytes, iworktotal, iworksofar)
            {
                self.job.total_bytes.store(total, std::sync::atomic::Ordering::Relaxed);
                self.job.done_bytes.store(done, std::sync::atomic::Ordering::Relaxed);
            }
            Ok(())
        }

        fn ResetTimer(&self) -> windows_core::Result<()> {
            Ok(())
        }

        fn PauseTimer(&self) -> windows_core::Result<()> {
            Ok(())
        }

        fn ResumeTimer(&self) -> windows_core::Result<()> {
            Ok(())
        }
    }

    /// Runs `f` on a new IFileOperation and performs it: the shell shows its
    /// own progress and conflict dialogs.
    fn with_file_operation_flags(
        flags: u32,
        f: impl FnOnce(&windows::Win32::UI::Shell::IFileOperation) -> windows::core::Result<()>,
    ) -> Result<(), String> {
        use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
        use windows::Win32::UI::Shell::{FileOperation, IFileOperation};
        unsafe {
            let _com = crate::winutil::ComGuard::sta();
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| e.message())?;
            // Without its flags (undo, recycle) the operation is another
            // one: a delete instead of a move to the Recycle Bin.
            op.SetOperationFlags(windows::Win32::UI::Shell::FILEOPERATION_FLAGS(flags)).map_err(|e| e.message())?;
            f(&op).map_err(|e| e.message())?;
            match op.PerformOperations() {
                // Success may still mean the user stopped some of it.
                Ok(()) if op.GetAnyOperationsAborted().is_ok_and(|b| b.as_bool()) => Err(tr("отменено").into()),
                Ok(()) => Ok(()),
                // Cancelled in the shell's dialog or via progress sink E_ABORT.
                Err(e) if matches!(e.code().0 as u32, HRESULT_ERROR_CANCELLED | HRESULT_E_ABORT) => {
                    Err(tr("отменено").into())
                }
                Err(e) => Err(e.message()),
            }
        }
    }

    fn with_file_operation(
        f: impl FnOnce(&windows::Win32::UI::Shell::IFileOperation) -> windows::core::Result<()>,
    ) -> Result<(), String> {
        with_file_operation_flags(FOF_ALLOWUNDO.0, f)
    }

    /// Runs a shell/MTP copy or move inside FolderFox's Job panel with preflight
    /// read-only & free-space checks, live progress, cancellation, and partial cleanup.
    pub fn shell_transfer_job(
        job: &std::sync::Arc<super::Job>,
        op: FileOp,
        sources: &[PathBuf],
        dest: &Path,
    ) -> Result<(), String> {
        use std::sync::atomic::Ordering;
        use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
        use windows::Win32::UI::Shell::{
            FILEOPERATION_FLAGS, FOF_NOCONFIRMMKDIR, FOF_SILENT, FOFX_NOMINIMIZEBOX, FileOperation,
            IFileOperation, IFileOperationProgressSink,
        };
        let _com = crate::winutil::ComGuard::sta();
        let dest_item = shell_item(dest)?;
        let mut known_total_bytes = 0u64;
        let mut known_total_files = 0u64;

        if matches!(crate::location::Location::parse(dest), crate::location::Location::Shell(_)) {
            check_mtp_writable(&dest_item)?;
            *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("подсчёт…").to_string();
            let (local_bytes, local_files) = super::scan_local_source_totals(sources, &job.cancel);
            if job.cancel.load(Ordering::Relaxed) {
                return Err(tr("отменено").into());
            }
            if local_bytes > 0 {
                let free = query_mtp_free_space(&dest_item);
                super::check_mtp_space(local_bytes, free)?;
            }
            known_total_bytes = local_bytes;
            known_total_files = local_files;
        }

        if known_total_bytes > 0 {
            job.total_bytes.store(known_total_bytes, Ordering::Relaxed);
        }
        job.total_files.store(
            if known_total_files > 0 { known_total_files } else { sources.len() as u64 },
            Ordering::Relaxed,
        );

        let mut items = Vec::with_capacity(sources.len());
        for p in sources {
            if job.cancel.load(Ordering::Relaxed) {
                return Err(tr("отменено").into());
            }
            items.push(shell_item(p)?);
        }

        let sink_obj = windows_core::ComObject::new(ShellProgressSink {
            job: job.clone(),
            known_total_bytes,
            tracker: std::sync::Mutex::new(super::MtpPartialTracker::default()),
        });
        let sink: IFileOperationProgressSink = sink_obj.to_interface();

        let (result, aborted) = unsafe {
            let fo: IFileOperation =
                CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| e.message())?;
            let flags = FOF_ALLOWUNDO.0 | FOF_SILENT.0 | FOF_NOCONFIRMMKDIR.0 | FOFX_NOMINIMIZEBOX.0;
            fo.SetOperationFlags(FILEOPERATION_FLAGS(flags)).map_err(|e| e.message())?;
            let cookie = fo.Advise(&sink).map_err(|e| e.message())?;
            let queue_res = (|| -> windows::core::Result<()> {
                for item in &items {
                    match op {
                        FileOp::Copy => fo.CopyItem(item, &dest_item, PCWSTR::null(), None)?,
                        FileOp::Move => fo.MoveItem(item, &dest_item, PCWSTR::null(), None)?,
                        _ => {}
                    }
                }
                Ok(())
            })();
            let out = match queue_res {
                Err(e) => (Err(e.message()), false),
                Ok(()) => match fo.PerformOperations() {
                    Ok(()) if fo.GetAnyOperationsAborted().is_ok_and(|b| b.as_bool()) => {
                        (Err(tr("отменено").into()), true)
                    }
                    Ok(()) => (Ok(()), false),
                    Err(e)
                        if job.cancel.load(Ordering::Relaxed)
                            || matches!(e.code().0 as u32, HRESULT_ERROR_CANCELLED | HRESULT_E_ABORT) =>
                    {
                        (Err(tr("отменено").into()), true)
                    }
                    Err(e) => (Err(e.message()), true),
                },
            };
            let _ = fo.Unadvise(cookie);
            out
        };

        let cleanup_targets = sink_obj
            .tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .finish(aborted || job.cancel.load(Ordering::Relaxed));
        if !cleanup_targets.is_empty() {
            cleanup_partial_shell_items(cleanup_targets);
        }

        if result.is_ok() {
            let total = job.total_bytes.load(Ordering::Relaxed);
            if total > 0 {
                job.done_bytes.store(total, Ordering::Relaxed);
            }
        }
        result
    }

    pub fn shell_op(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> Result<(), String> {
        let _com = crate::winutil::ComGuard::sta();
        let dest_item = dest.map(shell_item).transpose()?;
        if matches!(op, FileOp::Copy | FileOp::Move)
            && let (Some(dest_path), Some(di)) = (dest, dest_item.as_ref())
            && matches!(crate::location::Location::parse(dest_path), crate::location::Location::Shell(_))
        {
            check_mtp_writable(di)?;
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let (local_bytes, _) = super::scan_local_source_totals(sources, &cancel);
            if local_bytes > 0 {
                let free = query_mtp_free_space(di);
                super::check_mtp_space(local_bytes, free)?;
            }
        }
        let items: Vec<_> = sources.iter().map(|p| shell_item(p)).collect::<Result<_, _>>()?;
        with_file_operation(|fo| unsafe {
            for item in &items {
                match (op, &dest_item) {
                    (FileOp::Copy, Some(d)) => fo.CopyItem(item, d, PCWSTR::null(), None)?,
                    (FileOp::Move, Some(d)) => fo.MoveItem(item, d, PCWSTR::null(), None)?,
                    // Phones have no Recycle Bin; the shell asks before deleting.
                    (FileOp::Recycle | FileOp::DeletePermanently, _) => fo.DeleteItem(item, None)?,
                    _ => {}
                }
            }
            Ok(())
        })
    }

    pub fn shell_rename(path: &Path, name: &str) -> Result<(), String> {
        let item = shell_item(path)?;
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        with_file_operation(|fo| unsafe { fo.RenameItem(&item, PCWSTR(name.as_ptr()), None) })
    }

    pub fn shell_new_folder(parent: &Path, name: &str) -> Result<(), String> {
        let _com = crate::winutil::ComGuard::sta();
        let dest = shell_item(parent)?;
        if matches!(crate::location::Location::parse(parent), crate::location::Location::Shell(_)) {
            check_mtp_writable(&dest)?;
        }
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        with_file_operation(|fo| unsafe {
            fo.NewItem(&dest, 0x10, PCWSTR(name.as_ptr()), PCWSTR::null(), None)
        })
    }

    /// Copies a shell item (a file on a phone) into a temp folder and returns
    /// its path there, for opening with the default app. The copy is
    /// read-only: what is saved to it does not get back to the phone.
    pub fn copy_out(path: &Path) -> Result<PathBuf, String> {
        let base = super::open_temp_dir("shell", &path.to_string_lossy());
        let dir = super::new_copy_dir(&base, std::time::Duration::from_secs(60)).map_err(|e| e.to_string())?;
        let copy = copy_into(path, &dir)?;
        if let Ok(made) = std::fs::metadata(&copy) {
            crate::cloud_vfs::seal_copy(&copy, &made);
        }
        Ok(copy)
    }

    fn copy_into(path: &Path, dir: &Path) -> Result<PathBuf, String> {
        let raw_name = crate::fs::display_name(path);
        let safe_name = Path::new(&raw_name)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty() && *n != "." && *n != "..")
            .unwrap_or("item")
            .to_string();
        let target = dir.join(&safe_name);
        shell_op(FileOp::Copy, &[path.to_path_buf()], Some(dir))?;
        if target.exists() {
            return Ok(target);
        }
        // Explorer display name can omit extensions on some MTP devices: fall back to the file created inside `dir`.
        if let Ok(mut rd) = std::fs::read_dir(dir)
            && let Some(Ok(first)) = rd.next()
            && first.path().is_file()
        {
            return Ok(first.path());
        }
        Err(tr("файл не скопировался").to_string())
    }

    /// Opens `path` with its program, never on the window's thread:
    /// launching a program can show SmartScreen, UAC or a compatibility
    /// prompt, whose modal message loop there ran the app's timers while it
    /// was busy and crashed it ("RefCell already borrowed"). Returns at once;
    /// an error only goes to the log. Callers that tell the user about a
    /// failure use `ops::open_reporting`.
    pub fn open(path: &Path) -> Result<(), String> {
        let owned = path.to_path_buf();
        std::thread::Builder::new()
            .name("folderfox-open".into())
            .spawn(move || {
                if let Err(e) = open_wait(&owned) {
                    crate::report::note(format!("open failed: {e}"));
                }
            })
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// The shell call itself; blocks until the program starts or fails.
    /// Off the window's thread only.
    pub fn open_wait(path: &Path) -> Result<(), String> {
        let _com = crate::winutil::ComGuard::sta();
        open_here(path)
    }

    fn open_here(path: &Path) -> Result<(), String> {
        // A file on a phone has no path to hand to its app: copy it out first.
        let copied;
        let path = if matches!(crate::location::Location::parse(path), crate::location::Location::Shell(_)) {
            copied = copy_out(path)?;
            copied.as_path()
        } else {
            path
        };
        // Launch Windows Photos / Media Player with sibling files so Back/Next works.
        if folderfox_win::neighbours::opens_in_windows_media_app(path)
            && folderfox_win::neighbours::launch_with_neighbours(path, "System.ItemNameDisplay", true).is_ok()
        {
            return Ok(());
        }
        let file = wide(path);
        let result = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(file.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // Values above 32 mean success.
        if result.0 as isize > 32 {
            Ok(())
        } else {
            Err(trf("ShellExecute вернул {}", &[&(result.0 as isize)]))
        }
    }

    pub fn file_op(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> Result<(), String> {
        // Fast parallel permanent delete or instant local-drive Recycle Bin move;
        // fall back to Shell only for locked/UAC/cloud/network/policy items.
        let remaining: Vec<PathBuf>;
        let sources = if op == FileOp::DeletePermanently {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let out = folderfox_win::fastdelete::delete_many(sources, &cancel);
            if out.failed.is_empty() {
                return Ok(());
            }
            remaining = out.failed.into_iter().map(|(p, _)| p).collect();
            &remaining[..]
        } else if op == FileOp::Recycle && super::FAST_RECYCLE.load(std::sync::atomic::Ordering::Relaxed) {
            let out = folderfox_win::fast_recycle::recycle_many(sources);
            if out.fallback.is_empty() {
                return Ok(());
            }
            remaining = out.fallback;
            &remaining[..]
        } else {
            sources
        };
        shell_part(op, sources, dest)
    }

    /// Delete / trash as a job: the fast paths report progress and can be
    /// cancelled; whatever they cannot do goes to the shell (its own dialog).
    pub fn delete_job(job: &super::Job, op: FileOp, sources: &[PathBuf]) -> Result<(), String> {
        use std::sync::atomic::Ordering::Relaxed;
        let remaining: Vec<PathBuf>;
        let stop = || !job.proceed();
        if op == FileOp::DeletePermanently {
            *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("подсчёт…").to_string();
            let out = folderfox_win::fastdelete::delete_many_with(
                sources,
                &stop,
                Some(&job.total_files),
                Some(&job.done_files),
            );
            if job.cancel.load(Relaxed) {
                return Err(tr("отменено").into());
            }
            if out.failed.is_empty() {
                return Ok(());
            }
            remaining = out.failed.into_iter().map(|(p, _)| p).collect();
        } else if op == FileOp::Recycle && super::FAST_RECYCLE.load(Relaxed) {
            job.total_files.store(sources.len() as u64, Relaxed);
            let mut fallback = Vec::new();
            for chunk in sources.chunks(64) {
                if stop() {
                    return Err(tr("отменено").into());
                }
                *job.current.lock().unwrap_or_else(|e| e.into_inner()) = chunk[0]
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                fallback.extend(folderfox_win::fast_recycle::recycle_many(chunk).fallback);
                job.done_files.fetch_add(chunk.len() as u64, Relaxed);
            }
            if fallback.is_empty() {
                return Ok(());
            }
            remaining = fallback;
        } else {
            remaining = sources.to_vec();
        }
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        shell_part(op, &remaining, None)
    }

    /// The shell (`IFileOperation`) part of `file_op`.
    fn shell_part(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> Result<(), String> {
        let _com = crate::winutil::ComGuard::sta();
        let items: Vec<_> = sources.iter().map(|p| shell_item(p)).collect::<Result<_, _>>()?;
        let dest_item = dest.map(shell_item).transpose()?;
        let flags = match op {
            FileOp::Copy | FileOp::Move => FOF_ALLOWUNDO.0,
            // WANTNUKEWARNING: ask when an item can't go to Recycle Bin (network/removable/huge).
            FileOp::Recycle => FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_WANTNUKEWARNING.0,
            FileOp::DeletePermanently => FOF_NOCONFIRMATION.0,
        };
        with_file_operation_flags(flags, |fo| unsafe {
            for item in &items {
                match (op, &dest_item) {
                    (FileOp::Copy, Some(d)) => fo.CopyItem(item, d, PCWSTR::null(), None)?,
                    (FileOp::Move, Some(d)) => fo.MoveItem(item, d, PCWSTR::null(), None)?,
                    (FileOp::Recycle | FileOp::DeletePermanently, _) => fo.DeleteItem(item, None)?,
                    _ => {}
                }
            }
            Ok(())
        })
    }

    /// Opens the clipboard for our window. Another app often holds it for a
    /// moment, so retry briefly. A NULL owner would make SetClipboardData fail
    /// after EmptyClipboard, hence the active window handle.
    unsafe fn open_clipboard() -> windows::core::Result<()> {
        let owner = unsafe { GetActiveWindow() };
        let owner = (!owner.is_invalid()).then_some(owner);
        let mut last = Ok(());
        for _ in 0..10 {
            last = unsafe { OpenClipboard(owner) };
            if last.is_ok() {
                return last;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        last
    }

    /// Copies `bytes` into a new movable global block and hands it to the
    /// clipboard. On failure the block is freed; on success the clipboard owns it.
    unsafe fn set_global(format: u32, bytes: &[u8], zeroed_prefix: usize) -> windows::core::Result<()> {
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, zeroed_prefix + bytes.len())?;
            let ptr = GlobalLock(mem) as *mut u8;
            if ptr.is_null() {
                let _ = GlobalFree(Some(mem));
                return Err(windows::core::Error::from_thread());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.add(zeroed_prefix), bytes.len());
            let _ = GlobalUnlock(mem);
            if let Err(e) = SetClipboardData(format, Some(HANDLE(mem.0))) {
                let _ = GlobalFree(Some(mem));
                return Err(e);
            }
            Ok(())
        }
    }

    pub fn clipboard_set(paths: &[PathBuf], cut: bool) -> Result<(), String> {
        // DROPFILES header followed by the double-NUL wide path list.
        let list = multi_wide(paths);
        let header = DROPFILES {
            pFiles: std::mem::size_of::<DROPFILES>() as u32,
            fWide: true.into(),
            ..Default::default()
        };
        let mut payload = Vec::with_capacity(std::mem::size_of::<DROPFILES>() + list.len() * 2);
        payload.extend_from_slice(unsafe {
            std::slice::from_raw_parts(
                &header as *const DROPFILES as *const u8,
                std::mem::size_of::<DROPFILES>(),
            )
        });
        payload.extend(list.iter().flat_map(|c| c.to_le_bytes()));
        let effect = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY | DROPEFFECT_LINK };

        unsafe {
            open_clipboard().map_err(|e| e.to_string())?;
            let result = (|| -> windows::core::Result<()> {
                EmptyClipboard()?;
                // The drop effect goes first: without it a cut would paste as a copy.
                let format = RegisterClipboardFormatW(w!("Preferred DropEffect"));
                if format != 0 {
                    set_global(format, &effect.to_le_bytes(), 0)?;
                }
                set_global(CF_HDROP.0 as u32, &payload, 0)?;
                Ok(())
            })();
            let _ = CloseClipboard();
            result.map_err(|e| e.to_string())
        }
    }

    pub fn shell_verb(path: &Path, verb: &str) -> Result<(), String> {
        use windows::Win32::UI::Shell::{SEE_MASK_INVOKEIDLIST, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
        let file = wide(path);
        let verb_w: Vec<u16> = verb.encode_utf16().chain(std::iter::once(0)).collect();
        let dir = path.parent().map(wide);
        unsafe {
            let _com = crate::winutil::ComGuard::sta();
            let mut info = SHELLEXECUTEINFOW {
                cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
                // Verbs of context menu handlers (pin to Start) need the item's menu.
                fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_NOASYNC,
                lpVerb: PCWSTR(verb_w.as_ptr()),
                lpFile: PCWSTR(file.as_ptr()),
                lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            ShellExecuteExW(&mut info).map_err(|e| e.message().to_string())
        }
    }

    pub fn resolve_shortcut(path: &Path) -> Option<PathBuf> {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        use windows::core::Interface as _;
        let file = wide(path);
        unsafe {
            let _com = crate::winutil::ComGuard::sta();
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            link.cast::<IPersistFile>().ok()?.Load(PCWSTR(file.as_ptr()), STGM_READ).ok()?;
            let mut buf = [0u16; 1024];
            link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
            let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
            (len > 0).then(|| PathBuf::from(OsString::from_wide(&buf[..len])))
        }
    }

    pub fn clipboard_forget() {}

    pub fn clipboard_get() -> Option<(Vec<PathBuf>, bool)> {
        unsafe {
            open_clipboard().ok()?;
            let result = (|| {
                let handle = GetClipboardData(CF_HDROP.0 as u32).ok()?;
                let drop = HDROP(handle.0);
                let count = DragQueryFileW(drop, u32::MAX, None);
                let mut paths = Vec::with_capacity((count as usize).min(100_000));
                for i in 0..count {
                    let len = DragQueryFileW(drop, i, None) as usize;
                    if len == 0 {
                        continue;
                    }
                    let mut buf = vec![0u16; len + 1];
                    let got = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
                    if got > 0 {
                        paths.push(PathBuf::from(OsString::from_wide(&buf[..got])));
                    }
                }
                if paths.is_empty() {
                    return None;
                }

                let format = RegisterClipboardFormatW(w!("Preferred DropEffect"));
                let cut = if format != 0 {
                    match GetClipboardData(format) {
                        Ok(h) if !h.is_invalid() => {
                            let mem = HGLOBAL(h.0);
                            let sz = GlobalSize(mem);
                            let p = GlobalLock(mem) as *const u32;
                            let cut = !p.is_null()
                                && sz >= std::mem::size_of::<u32>()
                                && (std::ptr::read_unaligned(p) & DROPEFFECT_MOVE) != 0;
                            let _ = GlobalUnlock(mem);
                            cut
                        }
                        _ => false,
                    }
                } else {
                    false
                };
                Some((paths, cut))
            })();
            let _ = CloseClipboard();
            result
        }
    }
}

#[cfg(not(windows))]
mod imp {
    //! Minimal fallbacks so the crate builds and runs on Linux for development.
    use super::FileOp;
    use crate::i18n::tr;
    use std::io::{Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use std::sync::Mutex;

    static CLIPBOARD: Mutex<Option<(Vec<PathBuf>, bool)>> = Mutex::new(None);

    pub(super) fn open_wait_or_watch(path: &Path) -> super::OpenOutcome {
        open_cmd_or_watch("xdg-open", &[path.as_os_str()], std::time::Duration::from_millis(1500))
    }

    fn open_cmd_or_watch(program: &str, args: &[&std::ffi::OsStr], initial_wait: std::time::Duration) -> super::OpenOutcome {
        use std::process::Stdio;
        use std::time::{Duration, Instant};
        let mut child = match Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return super::OpenOutcome::Failed(e.to_string()),
        };
        let deadline = Instant::now() + initial_wait;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return match opener_result(status) {
                        Ok(()) => super::OpenOutcome::Done,
                        Err(e) => super::OpenOutcome::Failed(e),
                    };
                }
                Ok(None) if Instant::now() >= deadline => {
                    let (tx, rx) = futures::channel::oneshot::channel();
                    let _ = std::thread::Builder::new().name("xdg-open-reap".into()).spawn(move || {
                        let res = match child.wait() {
                            Ok(status) => opener_result(status),
                            Err(e) => Err(e.to_string()),
                        };
                        let _ = tx.send(res);
                    });
                    return super::OpenOutcome::Running { rx, recent: None };
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(e) => return super::OpenOutcome::Failed(e.to_string()),
            }
        }
    }

    fn opener_result(status: std::process::ExitStatus) -> Result<(), String> {
        if status.success() {
            Ok(())
        } else if let Some(code) = status.code() {
            Err(crate::i18n::trf("xdg-open завершился с кодом {}", &[&code]))
        } else {
            Err(tr("прервано").to_string())
        }
    }

    #[cfg(all(test, unix))]
    #[test]
    fn failed_opener_is_reported() {
        use std::os::unix::process::ExitStatusExt as _;
        assert!(opener_result(std::process::ExitStatus::from_raw(0)).is_ok());
        assert!(opener_result(std::process::ExitStatus::from_raw(3 << 8)).unwrap_err().contains('3'));
        assert!(opener_result(std::process::ExitStatus::from_raw(9)).is_err());
    }

    #[cfg(all(test, unix))]
    #[test]
    fn late_opener_failure_is_delivered() {
        use std::ffi::OsStr;
        let outcome = open_cmd_or_watch(
            "/bin/sh",
            &[OsStr::new("-c"), OsStr::new("sleep 0.25; exit 3")],
            std::time::Duration::from_millis(40),
        );
        match outcome {
            super::OpenOutcome::Running { rx, .. } => {
                let res = futures::executor::block_on(rx).expect("watcher channel closed");
                assert!(res.unwrap_err().contains('3'));
            }
            super::OpenOutcome::Done => panic!("expected Running, got Done"),
            super::OpenOutcome::Failed(e) => panic!("expected Running, got immediate Failed: {e}"),
        }
    }

    pub fn open(path: &Path) -> Result<(), String> {
        let mut child = std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map_err(|e| e.to_string())?;
        // Reap the child so it does not stay a zombie.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    pub fn file_op(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        if op == FileOp::DeletePermanently {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            return crate::linux_ext::fast_delete_many(sources, &cancel);
        }
        for src in sources {
            let name = src.file_name().ok_or("bad name")?;
            let res = match op {
                FileOp::Copy | FileOp::Move => {
                    let dest = dest.ok_or("no destination")?;
                    // Never overwrite: an existing name gets " (копия)".
                    let target = unique_target(dest, name);
                    if op == FileOp::Copy {
                        copy_recursive(src, &target)
                    } else {
                        match std::fs::rename(src, &target) {
                            // Another filesystem: copy, then remove the source.
                            Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
                                copy_recursive(src, &target).and_then(|()| remove(src))
                            }
                            other => other,
                        }
                    }
                }
                FileOp::Recycle => trash(src).map_err(std::io::Error::other),
                FileOp::DeletePermanently => remove(src),
            };
            res.map_err(|e| format!("{}: {e}", src.display()))?;
        }
        Ok(())
    }

    /// Delete / trash as a job: permanent deletes count the files first and
    /// report per removed entry, trashing reports per item.
    pub fn delete_job(job: &super::Job, op: FileOp, sources: &[PathBuf]) -> Result<(), String> {
        use std::sync::atomic::Ordering::Relaxed;
        #[cfg(target_os = "linux")]
        if op == FileOp::DeletePermanently {
            *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("подсчёт…").to_string();
            return crate::linux_ext::fast_delete_progress(
                sources,
                &|| !job.proceed(),
                Some(&job.total_files),
                Some(&job.done_files),
            );
        }
        job.total_files.store(sources.len() as u64, Relaxed);
        for src in sources {
            if !job.proceed() {
                return Err(tr("отменено").into());
            }
            *job.current.lock().unwrap_or_else(|e| e.into_inner()) =
                src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            match op {
                FileOp::Recycle => trash(src),
                _ => remove(src).map_err(|e| e.to_string()),
            }
            .map_err(|e| format!("{}: {e}", src.display()))?;
            job.done_files.fetch_add(1, Relaxed);
        }
        Ok(())
    }

    fn remove(path: &Path) -> std::io::Result<()> {
        if std::fs::symlink_metadata(path)?.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        }
    }

    /// `dest/name`, or `name (копия)`, `name (копия 2)`... when taken.
    fn unique_target(dest: &Path, name: &std::ffi::OsStr) -> PathBuf {
        let first = dest.join(name);
        if std::fs::symlink_metadata(&first).is_err() {
            return first;
        }
        let name = name.to_string_lossy();
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => (&name[..i], &name[i..]),
            _ => (&name[..], ""),
        };
        (1..)
            .map(|n| {
                let suffix = crate::i18n::copy_suffix(n);
                dest.join(format!("{stem}{suffix}{ext}"))
            })
            .find(|p| std::fs::symlink_metadata(p).is_err())
            .unwrap()
    }

    fn copy_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
        let meta = std::fs::symlink_metadata(src)?;
        if meta.file_type().is_symlink() {
            #[cfg(unix)]
            return std::os::unix::fs::symlink(std::fs::read_link(src)?, dst);
            #[cfg(not(unix))]
            return std::fs::copy(src, dst).map(|_| ());
        }
        if meta.is_dir() {
            std::fs::create_dir(dst)?;
            for item in std::fs::read_dir(src)? {
                let item = item?;
                copy_recursive(&item.path(), &dst.join(item.file_name()))?;
            }
            Ok(())
        } else {
            std::fs::copy(src, dst).map(|_| ())
        }
    }

    // ------------------------------------------------------------ clipboard
    // The system clipboard. On Linux, clipboard_set first starts the
    // `folderfox --clipboard-serve` helper (src/clipboard_serve.rs), which offers
    // gnome-copied-files and plain-text paths at once, like Thunar. The fallback is wl-clipboard (Wayland) or xclip (X11):
    // wl-copy/xclip serve one type per call: a copy is text/uri-list, which
    // every app reads; a cut is x-special/gnome-copied-files ("cut\n" + URIs),
    // the only common type that carries the cut flag. CLIPBOARD is only the
    // fallback when no tool works.

    /// Starts `folderfox --clipboard-serve`, which owns the clipboard with every
    /// target at once (gnome-copied-files, plain paths) until another
    /// app copies. True once it reported that it owns the clipboard; the child
    /// is then left running detached (reaped by a thread).
    #[cfg(target_os = "linux")]
    fn spawn_clipboard_helper(paths: &[PathBuf], cut: bool) -> bool {
        use std::os::unix::process::CommandExt;
        let set = |v: &str| std::env::var_os(v).is_some_and(|x| !x.is_empty());
        if !set("WAYLAND_DISPLAY") && !set("DISPLAY") {
            return false;
        }
        let request = crate::clipboard_serve::encode_request(paths, cut, crate::clipboard_serve::offer_uri_list());
        if request.len() > crate::clipboard_serve::MAX_REQUEST_BYTES {
            return false;
        }
        let Ok(exe) = std::env::current_exe() else { return false };
        let Ok(mut child) = Command::new(exe)
            .arg("--clipboard-serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
        else {
            return false;
        };
        let (w_tx, w_rx) = std::sync::mpsc::sync_channel(1);
        if let Some(mut stdin) = child.stdin.take() {
            std::thread::spawn(move || {
                let ok = stdin.write_all(&request).is_ok() && stdin.flush().is_ok();
                let _ = w_tx.send(ok);
            });
        } else {
            let _ = w_tx.send(false);
        }
        let ack = child
            .stdout
            .take()
            .is_some_and(|out| crate::clipboard_serve::wait_ack(out, Duration::from_secs(3)));
        let wrote = w_rx.recv_timeout(Duration::from_millis(200)).unwrap_or(false);
        let ok = ack && wrote;
        if !ok {
            let _ = child.kill();
        }
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        ok
    }

    pub fn clipboard_set(paths: &[PathBuf], cut: bool) -> Result<(), String> {
        *CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = Some((paths.to_vec(), cut));
        #[cfg(target_os = "linux")]
        if spawn_clipboard_helper(paths, cut) {
            return Ok(());
        }
        // Fallback: one type per wl-copy/xclip call.
        if let Some(tool) = tool() {
            let uris: Vec<String> = paths.iter().map(|p| uri_encode(p)).collect();
            let (mime, text) = if cut {
                ("x-special/gnome-copied-files", format!("cut\n{}", uris.join("\n")))
            } else {
                ("text/uri-list", format!("{}\r\n", uris.join("\r\n")))
            };
            let cmd = match tool {
                Tool::Wayland => {
                    let mut c = Command::new("wl-copy");
                    c.args(["--type", mime]);
                    c
                }
                Tool::X11 => {
                    let mut c = Command::new("xclip");
                    c.args(["-selection", "clipboard", "-t", mime, "-i"]);
                    c
                }
            };
            // A failure leaves the in-process copy: paste inside FolderFox works.
            let _ = run_timeout(cmd, Some(text.into_bytes()), false, Duration::from_secs(3));
        }
        Ok(())
    }

    pub fn clipboard_forget() {
        *CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn clipboard_get() -> Option<(Vec<PathBuf>, bool)> {
        let own = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(tool) = tool() else { return own };
        let wl = matches!(tool, Tool::Wayland);
        let list_cmd = if wl {
            let mut c = Command::new("wl-paste");
            c.arg("--list-types");
            c
        } else {
            let mut c = Command::new("xclip");
            c.args(["-selection", "clipboard", "-t", "TARGETS", "-o"]);
            c
        };
        // Tool hung or did not start: our own copy. Nothing copied: nothing to paste.
        let Some((ok, types)) = run_timeout(list_cmd, None, true, Duration::from_secs(2)) else { return own };
        if !ok {
            return None;
        }
        let types = String::from_utf8_lossy(&types).into_owned();
        let has = |t: &str| types.lines().any(|l| l.trim() == t);
        let pick = if has("x-special/gnome-copied-files") {
            "x-special/gnome-copied-files"
        } else if has("text/uri-list") {
            "text/uri-list"
        } else {
            types
                .lines()
                .map(str::trim)
                .find(|l| l.starts_with("text/plain") || *l == "UTF8_STRING" || *l == "STRING")?
        };
        let cmd = if wl {
            let mut c = Command::new("wl-paste");
            c.args(["--no-newline", "--type", pick]);
            c
        } else {
            let mut c = Command::new("xclip");
            c.args(["-selection", "clipboard", "-t", pick, "-o"]);
            c
        };
        let Some((true, data)) = run_timeout(cmd, None, true, Duration::from_secs(2)) else { return own };
        let text = String::from_utf8_lossy(&data).into_owned();
        // Only an explicit gnome header means a cut; uri-list / text never do.
        let (paths, cut) = match pick {
            "x-special/gnome-copied-files" => parse_gnome_files(&text),
            "text/uri-list" => (parse_uri_list(&text), false),
            _ => (parse_text_paths(&text), false),
        };
        if paths.is_empty() {
            return None;
        }
        Some((paths, cut))
    }

    /// Pastes clipboard PNG image or plain text into `dest` as a new file on Linux (Wayland/X11).
    pub fn paste_content_as_file(dest: &Path) -> Result<Vec<PathBuf>, String> {
        let Some(tool) = tool() else {
            return Err("Нет доступа к буферу обмена (установите wl-clipboard или xclip)".into());
        };
        let wl = matches!(tool, Tool::Wayland);
        let list_cmd = if wl {
            let mut c = Command::new("wl-paste");
            c.arg("--list-types");
            c
        } else {
            let mut c = Command::new("xclip");
            c.args(["-selection", "clipboard", "-t", "TARGETS", "-o"]);
            c
        };
        let Some((true, types_raw)) = run_timeout(list_cmd, None, true, Duration::from_secs(2)) else {
            return Err("Буфер обмена пуст".into());
        };
        let types = String::from_utf8_lossy(&types_raw);
        let has = |t: &str| types.lines().any(|l| l.trim() == t);
        let (mime, ext) = if has("image/png") {
            ("image/png", "png")
        } else if has("text/plain;charset=utf-8") {
            ("text/plain;charset=utf-8", "txt")
        } else if has("UTF8_STRING") {
            ("UTF8_STRING", "txt")
        } else if has("text/plain") {
            ("text/plain", "txt")
        } else {
            return Err("В буфере нет файла, изображения или текста".into());
        };
        let read_cmd = if wl {
            let mut c = Command::new("wl-paste");
            c.args(["--no-newline", "--type", mime]);
            c
        } else {
            let mut c = Command::new("xclip");
            c.args(["-selection", "clipboard", "-t", mime, "-o"]);
            c
        };
        let Some((true, data)) = run_timeout(read_cmd, None, true, Duration::from_secs(4)) else {
            return Err("Не удалось прочитать буфер обмена".into());
        };
        if data.is_empty() {
            return Err("Буфер обмена пуст".into());
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let name = format!("clipboard_{ts}.{ext}");
        let target = unique_target(dest, std::ffi::OsStr::new(&name));
        std::fs::write(&target, &data).map_err(|e| e.to_string())?;
        Ok(vec![target])
    }

    #[derive(Clone, Copy)]
    enum Tool {
        Wayland,
        X11,
    }

    fn in_path(name: &str) -> bool {
        std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
    }

    /// The clipboard tool of this session; PATH is scanned once.
    fn tool() -> Option<Tool> {
        static TOOL: std::sync::OnceLock<Option<Tool>> = std::sync::OnceLock::new();
        *TOOL.get_or_init(|| {
            let set = |v: &str| std::env::var_os(v).is_some_and(|x| !x.is_empty());
            if set("WAYLAND_DISPLAY") && in_path("wl-copy") && in_path("wl-paste") {
                Some(Tool::Wayland)
            } else if set("DISPLAY") && in_path("xclip") {
                Some(Tool::X11)
            } else {
                None
            }
        })
    }

    /// Runs `cmd` with a time limit (killed after it); stdin is fed from
    /// `input`, stdout captured (at most 4 MiB) when `capture`. None on
    /// spawn failure or timeout; else (success, stdout).
    pub(super) fn run_timeout(
        mut cmd: Command,
        input: Option<Vec<u8>>,
        capture: bool,
        limit: Duration,
    ) -> Option<(bool, Vec<u8>)> {
        cmd.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(if capture { Stdio::piped() } else { Stdio::null() })
            .stderr(Stdio::null());
        let mut child = cmd.spawn().ok()?;
        if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
            std::thread::spawn(move || {
                let _ = stdin.write_all(&data);
            });
        }
        let reader = child.stdout.take().map(|mut out| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = out.by_ref().take(4 << 20).read_to_end(&mut buf);
                buf
            })
        });
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(10)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let out = reader.and_then(|h| h.join().ok()).unwrap_or_default();
        status.map(|st| (st.success(), out))
    }

    /// `file:///a%20b` for an absolute path (everything but unreserved
    /// characters and '/' is percent-encoded, byte by byte).
    pub(super) fn uri_encode(path: &Path) -> String {
        use std::os::unix::ffi::OsStrExt;
        let mut out = String::from("file://");
        for &b in path.as_os_str().as_bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }

    /// The path of a `file://` URI (host empty or "localhost"); None otherwise.
    pub(super) fn uri_decode(uri: &str) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        let rest = uri.trim().strip_prefix("file://")?;
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        if !rest.starts_with('/') {
            return None;
        }
        let bytes = rest.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
                out.push(u8::from_str_radix(hex?, 16).ok()?);
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
    }

    const MAX_PATHS: usize = 100_000;

    pub(super) fn parse_uri_list(text: &str) -> Vec<PathBuf> {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .take(MAX_PATHS)
            .filter_map(uri_decode)
            .collect()
    }

    /// "copy\nfile:///a\nfile:///b" or "cut\n...".
    pub(super) fn parse_gnome_files(text: &str) -> (Vec<PathBuf>, bool) {
        let mut lines = text.lines();
        let cut = lines.next().is_some_and(|l| l.trim() == "cut");
        let rest: Vec<&str> = lines.collect();
        (parse_uri_list(&rest.join("\n")), cut)
    }

    /// Plain text: lines that are absolute paths or file:// URIs.
    pub(super) fn parse_text_paths(text: &str) -> Vec<PathBuf> {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(MAX_PATHS)
            .filter_map(|l| {
                if l.starts_with("file://") {
                    uri_decode(l)
                } else {
                    // Plain text that merely looks like a path must exist.
                    l.starts_with('/')
                        .then(|| PathBuf::from(l))
                        .filter(|p| std::fs::symlink_metadata(p).is_ok())
                }
            })
            .collect()
    }

    // ---------------------------------------------------------------- trash
    // freedesktop.org Trash spec 1.0: files/ + info/*.trashinfo.

    /// Moves `path` to the trash: own implementation first, `gio trash` when
    /// that fails. Never copies across devices.
    pub(super) fn trash(path: &Path) -> Result<(), String> {
        match trash_native(path, &home_trash_root(), unsafe { libc::getuid() }) {
            Ok(()) => Ok(()),
            Err(native) => match gio_trash(path) {
                Ok(()) => Ok(()),
                Err(g) => Err(format!("{native} (gio: {g})")),
            },
        }
    }

    fn gio_trash(path: &Path) -> Result<(), String> {
        let mut c = Command::new("gio");
        c.arg("trash").arg("--").arg(path);
        match run_timeout(c, None, false, Duration::from_secs(20)) {
            Some((true, _)) => Ok(()),
            Some((false, _)) => Err("failed".into()),
            None => Err("not available or timed out".into()),
        }
    }

    pub(super) fn home_trash_root() -> PathBuf {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")))
            .unwrap_or_else(|| PathBuf::from(format!("/tmp/folderfox-trash-{}", unsafe { libc::getuid() })));
        base.join("Trash")
    }

    fn make_private_dir(dir: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }

    /// Trashes `path` into `home_root` when it is on the same device, else
    /// into the trash of its mount's top directory.
    pub(super) fn trash_native(path: &Path, home_root: &Path, uid: u32) -> Result<(), String> {
        use std::os::unix::fs::MetadataExt;
        let err = |e: std::io::Error| e.to_string();
        let meta = std::fs::symlink_metadata(path).map_err(err)?;
        // The parent is resolved, the item itself is not (it may be a symlink).
        let abs = match (path.parent().filter(|p| !p.as_os_str().is_empty()), path.file_name()) {
            (Some(parent), Some(name)) => std::fs::canonicalize(parent).map_err(err)?.join(name),
            (None, Some(name)) => std::fs::canonicalize(".").map_err(err)?.join(name),
            _ => return Err("bad path".into()),
        };
        make_private_dir(&home_root.join("files")).map_err(err)?;
        make_private_dir(&home_root.join("info")).map_err(err)?;
        let home_dev = std::fs::metadata(home_root).map_err(err)?.dev();
        if home_dev == meta.dev() {
            return trash_to(home_root, None, &abs, &local_now()).map_err(err);
        }
        // Another mount: its own trash on the top directory of that mount.
        let mut top = abs.parent().map(Path::to_path_buf).unwrap_or_default();
        for anc in abs.ancestors().skip(1) {
            match std::fs::metadata(anc) {
                Ok(m) if m.dev() == meta.dev() => top = anc.to_path_buf(),
                _ => break,
            }
        }
        // Spec 1.0: $topdir/.Trash/$uid when .Trash is a sticky non-symlink
        // dir, else $topdir/.Trash-$uid; every dir must be ours with mode 0700.
        let shared = top.join(".Trash");
        let use_shared = std::fs::symlink_metadata(&shared)
            .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink() && m.mode() & 0o1000 != 0);
        let root = if use_shared {
            let r = shared.join(uid.to_string());
            match ensure_own_dir(&r, uid) {
                Ok(()) => r,
                Err(_) => {
                    let r = top.join(format!(".Trash-{uid}"));
                    ensure_own_dir(&r, uid).map_err(err)?;
                    r
                }
            }
        } else {
            let r = top.join(format!(".Trash-{uid}"));
            ensure_own_dir(&r, uid).map_err(err)?;
            r
        };
        ensure_own_dir(&root.join("files"), uid).map_err(err)?;
        ensure_own_dir(&root.join("info"), uid).map_err(err)?;
        trash_to(&root, Some(&top), &abs, &local_now()).map_err(err)
    }

    /// `dir` must be a real directory (not a symlink) owned by `uid` with no
    /// group/other access; it is created with mode 0700 (not recursively) when absent.
    fn ensure_own_dir(dir: &Path, uid: u32) -> std::io::Result<()> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        let meta = match std::fs::symlink_metadata(dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::DirBuilder::new().mode(0o700).create(dir) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
                std::fs::symlink_metadata(dir)?
            }
            Err(e) => return Err(e),
        };
        let non_posix = {
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::ffi::OsStrExt as _;
                std::ffi::CString::new(dir.as_os_str().as_bytes()).ok().is_some_and(|cs| {
                    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
                    if unsafe { libc::statfs(cs.as_ptr(), &mut st) } != 0 {
                        return false;
                    }
                    // FAT32 (MSDOS), exFAT, NTFS/NTFS3, FUSE (ntfs-3g/exfat-fuse), SMB2/CIFS.
                    matches!(
                        st.f_type as u64,
                        0x4d44 | 0x2011_bab0 | 0x5346_544e | 0x7366_746e | 0x6573_5546 | 0xfe53_4d42 | 0xff53_4d42
                    )
                })
            }
            #[cfg(not(target_os = "linux"))]
            {
                false
            }
        };
        if meta.is_dir() && !meta.file_type().is_symlink() && meta.uid() == uid && (meta.mode() & 0o077 == 0 || non_posix) {
            Ok(())
        } else {
            Err(std::io::Error::other(format!("unsafe trash dir {}", dir.display())))
        }
    }

    /// Renames without replacing an existing target (AlreadyExists then).
    fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            let cs = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
            if let (Ok(f), Ok(t)) = (cs(from), cs(to)) {
                let r = unsafe {
                    libc::syscall(
                        libc::SYS_renameat2,
                        libc::AT_FDCWD,
                        f.as_ptr(),
                        libc::AT_FDCWD,
                        t.as_ptr(),
                        libc::RENAME_NOREPLACE,
                    )
                };
                if r == 0 {
                    return Ok(());
                }
                let e = std::io::Error::last_os_error();
                // Old kernels / filesystems without the flag: re-check, then plain rename.
                if !matches!(e.raw_os_error(), Some(libc::ENOSYS) | Some(libc::EINVAL)) {
                    return Err(e);
                }
            }
        }
        if std::fs::symlink_metadata(to).is_ok() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        std::fs::rename(from, to)
    }

    /// Reserves a unique name in `root/info`, then renames the item into
    /// `root/files`. `top`: the stored path is relative to it.
    pub(super) fn trash_to(root: &Path, top: Option<&Path>, abs: &Path, now: &str) -> std::io::Result<()> {
        use std::io::ErrorKind;
        let name = abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
            _ => (name.clone(), String::new()),
        };
        let stored = match top {
            Some(t) => abs.strip_prefix(t).unwrap_or(abs).to_path_buf(),
            None => abs.to_path_buf(),
        };
        let encoded = uri_encode(&stored);
        let content = format!(
            "[Trash Info]\nPath={}\nDeletionDate={now}\n",
            encoded.trim_start_matches("file://")
        );
        for n in 0u32..10_000 {
            let cand = if n == 0 { name.clone() } else { format!("{stem} ({n}){ext}") };
            let info = root.join("info").join(format!("{cand}.trashinfo"));
            let dest = root.join("files").join(&cand);
            if std::fs::symlink_metadata(&dest).is_ok() {
                continue;
            }
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&info) {
                Ok(mut f) => {
                    let res = f.write_all(content.as_bytes()).and_then(|()| rename_noreplace(abs, &dest));
                    if let Err(e) = &res {
                        let _ = std::fs::remove_file(&info);
                        // The target appeared meanwhile: next name.
                        if e.kind() == ErrorKind::AlreadyExists {
                            continue;
                        }
                    }
                    return res;
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::other("no free name in the trash"))
    }

    fn local_now() -> String {
        chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
    }

    pub fn resolve_shortcut(_: &Path) -> Option<PathBuf> {
        None
    }

    pub fn shell_verb(_: &Path, _: &str) -> Result<(), String> {
        Err(tr("только в Windows").into())
    }

    pub fn shell_op(_: FileOp, _: &[PathBuf], _: Option<&Path>) -> Result<(), String> {
        Err(tr("только в Windows").into())
    }

    pub fn shell_transfer_job(
        _: &std::sync::Arc<super::Job>,
        _: FileOp,
        _: &[PathBuf],
        _: &Path,
    ) -> Result<(), String> {
        Err(tr("только в Windows").into())
    }

    pub fn unique_name(path: &Path) -> PathBuf {
        super::unique_sibling(path)
    }

    pub fn shell_rename(_: &Path, _: &str) -> Result<(), String> {
        Err(tr("только в Windows").into())
    }

    pub fn shell_new_folder(_: &Path, _: &str) -> Result<(), String> {
        Err(tr("только в Windows").into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn copies_from_a_phone_are_sealed_and_edits_kept() {
        use std::time::{Duration, UNIX_EPOCH};
        let base = tempfile::tempdir().unwrap();
        let copy = |keep: u64| {
            let p = new_copy_dir(base.path(), Duration::from_secs(keep)).unwrap().join("a.jpg");
            assert!(!p.exists(), "a folder of its own each time");
            std::fs::write(&p, "photo").unwrap();
            // The time of the phone, whole seconds.
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(1000)).unwrap();
            crate::cloud_vfs::seal_copy(&p, &std::fs::metadata(&p).unwrap());
            assert!(std::fs::metadata(&p).unwrap().permissions().readonly());
            p
        };
        let first = copy(0);
        // Saved to in spite of the flag, by way of a new file. On Windows,
        // overwriting a read-only target requires clearing its attribute first.
        #[cfg(windows)]
        {
            let mut perms = std::fs::metadata(&first).unwrap().permissions();
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(&first, perms);
        }
        std::fs::write(first.with_extension("new"), "my edit").unwrap();
        std::fs::rename(first.with_extension("new"), &first).unwrap();
        let second = copy(0);
        let third = copy(60);
        assert!(second.exists(), "a program may be starting with it");
        let fourth = copy(0);
        assert!(!second.exists() && !third.exists() && fourth.exists());
        assert!(!second.parent().unwrap().exists());
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "my edit");
    }

    #[test]
    fn protected_delete_rejects_system_roots() {
        assert!(is_protected_windows_path(r"\\?\C:\", "C:"));
        assert!(is_protected_windows_path(r"\\?\C:\Windows", "C:"));
        assert!(is_protected_windows_path(r"\\?\C:\Windows\", "C:"));
        assert!(is_protected_windows_path(r"\\?\C:\Program Files", "C:"));
        assert!(is_protected_windows_path(r"C:\Users", "C:"));
        assert!(!is_protected_windows_path(r"\\?\C:\Users\dev\work", "C:"));
        #[cfg(not(windows))]
        {
            assert!(is_protected_delete_target(Path::new("/")));
            assert!(is_protected_delete_target(Path::new("/etc")));
            assert!(is_protected_delete_target(Path::new("/usr")));
            assert!(!is_protected_delete_target(Path::new("/tmp/some-user-folder")));
        }
    }

    #[test]
    fn open_failures_make_one_message() {
        assert_eq!(open_failures_message(&[], 3), None);
        let one = [("a.txt".to_string(), "нет программы".to_string())];
        assert!(open_failures_message(&one, 1).unwrap().contains("a.txt"));
        let single_failure = open_failures_message(&one, 3).unwrap();
        assert!(single_failure.contains('1') && single_failure.contains('3') && single_failure.contains("a.txt"));
        let two = [one[0].clone(), ("b.txt".to_string(), "x".to_string())];
        let msg = open_failures_message(&two, 3).unwrap();
        assert!(msg.contains('2') && msg.contains('3') && msg.contains("a.txt") && !msg.contains("b.txt"), "{msg}");
    }

    #[test]
    fn finished_operations_name_the_folders_to_read_again() {
        let (src, arc) = (PathBuf::from("/a/src"), PathBuf::from("/a/box.zip/in"));
        let t = Touched::of(FileOp::Copy, &[src.join("x"), src.join("dir")], Some(&arc));
        assert!(t.affects(&arc) && t.affects(&arc.join("dir/deep")));
        assert!(!t.affects(&src), "a copy leaves the source folder alone");
        assert!(!t.affects(Path::new("/a/box.zip")));
        let t = Touched::of(FileOp::Move, &[src.join("x")], Some(Path::new("/b")));
        assert!(t.affects(&src) && t.affects(Path::new("/b")));
        let t = Touched::of(FileOp::DeletePermanently, &[arc.join("x")], None);
        assert!(t.affects(&arc) && !t.affects(&src));
    }

    #[test]
    fn a_failed_operation_is_reported_to_every_window_once() {
        let dir = std::env::temp_dir().join(format!("folderfox-touched-{}", std::process::id()));
        let (mut one, mut two) = (u64::MAX, 0);
        touched_since(&mut one);
        let _ = futures::executor::block_on(run(FileOp::Copy, vec![dir.join("missing")], Some(dir.clone())));
        assert!(touched_since(&mut one).iter().any(|t| t.affects(&dir)));
        assert!(!touched_since(&mut one).iter().any(|t| t.affects(&dir)));
        assert!(touched_since(&mut two).iter().any(|t| t.affects(&dir)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn clipboard_payloads_cover_all_targets() {
        use crate::clipboard_serve::Payloads;
        let paths = vec![PathBuf::from("/tmp/a b/файл.txt"), PathBuf::from("/x/y")];
        let copy = Payloads::build(&paths, false, false, uri_encode);
        assert_eq!(copy.uri_list, None);
        assert_eq!(
            String::from_utf8(copy.gnome.clone()).unwrap(),
            "copy\nfile:///tmp/a%20b/%D1%84%D0%B0%D0%B9%D0%BB.txt\nfile:///x/y"
        );
        // Plain text: raw paths, one per line, no URI encoding, no trailing newline.
        assert_eq!(String::from_utf8(copy.plain).unwrap(), "/tmp/a b/файл.txt\n/x/y");
        let cut = Payloads::build(&paths, true, true, uri_encode);
        assert!(cut.gnome.starts_with(b"cut\nfile://"));
        assert_eq!(
            String::from_utf8(cut.uri_list.unwrap()).unwrap(),
            "file:///tmp/a%20b/%D1%84%D0%B0%D0%B9%D0%BB.txt\r\nfile:///x/y\r\n"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn clipboard_request_roundtrip() {
        use crate::clipboard_serve::{decode_request, encode_request};
        let paths = vec![PathBuf::from("/tmp/a b/файл.txt"), PathBuf::from("/x\ny")];
        for cut in [false, true] {
            for uri in [false, true] {
                assert_eq!(decode_request(&encode_request(&paths, cut, uri)), Some((paths.clone(), cut, uri)));
            }
        }
        assert_eq!(decode_request(b"bogus\n/a\0"), None);
        assert_eq!(decode_request(b"copy\n"), None);
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-ops-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn wait(rx: futures::channel::oneshot::Receiver<Result<(), String>>) -> Result<(), String> {
        futures::executor::block_on(rx).unwrap()
    }

    #[test]
    fn copy_into_same_folder_keeps_both() {
        let d = tmp("copy-same");
        std::fs::write(d.join("a.txt"), "x").unwrap();
        wait(run(FileOp::Copy, vec![d.join("a.txt")], Some(d.clone()))).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "x");
        assert_eq!(std::fs::read_to_string(d.join("a (копия).txt")).unwrap(), "x");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn move_into_same_folder_is_a_no_op() {
        let d = tmp("move-same");
        std::fs::write(d.join("a.txt"), "data").unwrap();
        wait(run(FileOp::Move, vec![d.join("a.txt")], Some(d.clone()))).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "data");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn folder_into_itself_is_refused() {
        let d = tmp("into-self");
        std::fs::create_dir_all(d.join("A/sub")).unwrap();
        std::fs::write(d.join("A/f.txt"), "f").unwrap();
        assert!(wait(run(FileOp::Move, vec![d.join("A")], Some(d.join("A/sub")))).is_err());
        assert!(d.join("A/f.txt").exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn copies_a_tree() {
        let d = tmp("tree");
        std::fs::create_dir_all(d.join("src/x/y")).unwrap();
        std::fs::write(d.join("src/x/y/f.txt"), "deep").unwrap();
        std::fs::create_dir_all(d.join("dst")).unwrap();
        wait(run(FileOp::Copy, vec![d.join("src")], Some(d.join("dst")))).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("dst/src/x/y/f.txt")).unwrap(), "deep");
        assert!(!d.join("dst/src/x/y/f.txt.folderfox-part").exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_move_that_stops_halfway_keeps_what_it_did_undoable() {
        use crate::history::UndoEntry;
        let d = tmp("partial-move");
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/a.txt"), "A").unwrap();
        let sources = vec![d.join("src/a.txt"), d.join("src/gone.txt")];
        let dst = d.join("dst");
        let job = new_job(FileOp::Move, &sources, dst.clone());
        let mut done = queue::Done::default();
        assert!(queue::run_job_undo_into(&job, &sources, &dst, &mut done).is_err());
        let entries = done.entries();
        assert!(
            matches!(entries.as_slice(), [UndoEntry::Move(m)] if m == &vec![(d.join("src/a.txt"), dst.join("a.txt"))]),
            "{entries:?}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_that_stops_halfway_keeps_its_copies_undoable() {
        use crate::history::UndoEntry;
        use std::os::unix::fs::PermissionsExt as _;
        let d = tmp("partial-copy");
        std::fs::create_dir_all(d.join("src/box")).unwrap();
        std::fs::write(d.join("src/box/a.txt"), "A").unwrap();
        std::fs::write(d.join("src/b.txt"), "B").unwrap();
        std::fs::set_permissions(d.join("src/b.txt"), std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(d.join("src/b.txt")).is_ok() {
            return; // root reads everything
        }
        let sources = vec![d.join("src/box"), d.join("src/b.txt")];
        let dst = d.join("dst");
        let job = new_job(FileOp::Copy, &sources, dst.clone());
        let mut done = queue::Done::default();
        assert!(queue::run_job_undo_into(&job, &sources, &dst, &mut done).is_err());
        let entries = done.entries();
        assert!(
            matches!(
                entries.as_slice(),
                [UndoEntry::CopyManifest { files, dirs }]
                    if files.len() == 1
                        && files[0].path == dst.join("box/a.txt")
                        && dirs == &vec![dst.join("box")]
            ),
            "{entries:?}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_cancel_at_the_last_conflict_is_no_success() {
        let d = tmp("cancel-last-conflict");
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::create_dir_all(d.join("dst")).unwrap();
        std::fs::write(d.join("src/a.txt"), "new").unwrap();
        std::fs::write(d.join("dst/a.txt"), "old").unwrap();
        let sources = vec![d.join("src/a.txt")];
        let dst = d.join("dst");
        let job = new_job(FileOp::Copy, &sources, dst.clone());
        let result = std::thread::scope(|s| {
            s.spawn(|| {
                // Cancel while the job waits for the answer to its question.
                while job.asking.lock().unwrap().is_none() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                job.request_cancel();
            });
            run_job_undo(&job, &sources, &dst)
        });
        assert!(result.is_err(), "{result:?}");
        assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "old");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn move_across_moves_a_folder_and_refuses_a_taken_name() {
        let d = tmp("move-across");
        std::fs::create_dir_all(d.join("a/box/sub")).unwrap();
        std::fs::write(d.join("a/box/sub/f.txt"), "F").unwrap();
        std::fs::create_dir_all(d.join("b")).unwrap();
        assert_eq!(move_across(&d.join("a/box"), &d.join("b/box")), Ok(()));
        assert_eq!(std::fs::read_to_string(d.join("b/box/sub/f.txt")).unwrap(), "F");
        assert!(!d.join("a/box").exists());
        std::fs::write(d.join("a/x"), "1").unwrap();
        std::fs::write(d.join("b/x"), "2").unwrap();
        assert!(move_across(&d.join("a/x"), &d.join("b/x")).is_err());
        assert_eq!(std::fs::read_to_string(d.join("b/x")).unwrap(), "2");
        // "Keep both" named it "x (2)": its undo moves it back under "x".
        assert_eq!(move_across(&d.join("b/x"), &d.join("a/x (2)")), Ok(()));
        let names_in = |p: &Path| {
            let mut v: Vec<String> = std::fs::read_dir(p).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            v.sort();
            v
        };
        assert_eq!(std::fs::read_to_string(d.join("a/x (2)")).unwrap(), "2");
        assert_eq!(std::fs::read_to_string(d.join("a/x")).unwrap(), "1");
        assert_eq!(names_in(&d.join("a")), vec!["x", "x (2)"], "no stage folder is left");
        let _ = std::fs::remove_dir_all(&d);
    }

    fn job_with(op: FileOp, sources: &[PathBuf], dest: &Path, policy: Conflict) -> Job {
        let job = new_job(op, sources, dest.to_path_buf());
        *job.policy.lock().unwrap() = Some(policy);
        job
    }

    #[test]
    fn undo_never_covers_skipped_or_merged_targets() {
        use crate::history::UndoEntry;
        let d = tmp("undo-conflicts");
        std::fs::create_dir_all(d.join("src/box")).unwrap();
        std::fs::create_dir_all(d.join("dst/box")).unwrap();
        std::fs::write(d.join("src/a.txt"), "new").unwrap();
        std::fs::write(d.join("src/b.txt"), "new").unwrap();
        std::fs::write(d.join("src/box/in.txt"), "new").unwrap();
        std::fs::write(d.join("dst/a.txt"), "mine").unwrap();
        std::fs::write(d.join("dst/box/own.txt"), "mine").unwrap();
        let sources = vec![d.join("src/a.txt"), d.join("src/b.txt"), d.join("src/box")];
        let dst = d.join("dst");

        // Skip: the user's a.txt and box/ are not the job's to undo.
        let job = job_with(FileOp::Copy, &sources, &dst, Conflict::Skip);
        let Some(UndoEntry::CopyManifest { files, .. }) = run_job_undo(&job, &sources, &dst).unwrap() else { panic!() };
        let mut got: Vec<PathBuf> = files.into_iter().map(|f| f.path).collect();
        got.sort();
        assert_eq!(got, vec![dst.join("b.txt"), dst.join("box/in.txt")]);
        assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "mine");

        // Keep both: undo trashes the renamed copy, not the original.
        std::fs::remove_file(dst.join("b.txt")).unwrap();
        std::fs::remove_file(dst.join("box/in.txt")).unwrap();
        let job = job_with(FileOp::Copy, &sources[..1], &dst, Conflict::Rename);
        let Some(UndoEntry::CopyManifest { files, .. }) = run_job_undo(&job, &sources[..1], &dst).unwrap() else { panic!() };
        let got: Vec<PathBuf> = files.into_iter().map(|f| f.path).collect();
        assert_eq!(got, vec![dst.join("a (копия).txt")]);

        // Move with keep both: undo brings back the moved copy only; a
        // folder merged into an existing one is not moved back whole.
        let job = job_with(FileOp::Move, &sources, &dst, Conflict::Rename);
        let got = match run_job_undo(&job, &sources, &dst).unwrap() {
            Some(UndoEntry::Move(g)) => g,
            Some(UndoEntry::MoveMerge { moves, created_dirs, .. }) => {
                assert!(!created_dirs.contains(&dst.join("box")), "pre-existing box must not be in created_dirs");
                moves
            }
            other => panic!("unexpected undo entry: {other:?}"),
        };
        assert!(got.contains(&(d.join("src/a.txt"), dst.join("a (копия) (1).txt")))
            || got.contains(&(d.join("src/a.txt"), dst.join("a (копия 2).txt")))
            || got.iter().any(|(s, t)| s == &d.join("src/a.txt") && t != &dst.join("a.txt")), "{got:?}");
        assert!(!got.iter().any(|(_, t)| t == &dst.join("box") || t == &dst.join("a.txt")), "{got:?}");
        assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "mine");
        assert_eq!(std::fs::read_to_string(dst.join("box/own.txt")).unwrap(), "mine");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn copy_folder_into_same_parent_duplicates() {
        let d = tmp("copy-folder-same");
        std::fs::create_dir_all(d.join("box/sub")).unwrap();
        std::fs::write(d.join("box/sub/f.txt"), "hi").unwrap();
        wait(run(FileOp::Copy, vec![d.join("box")], Some(d.clone()))).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("box/sub/f.txt")).unwrap(), "hi");
        assert_eq!(std::fs::read_to_string(d.join("box (копия)/sub/f.txt")).unwrap(), "hi");
        assert!(!d.join("box/box").exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(not(windows))]
    mod linux {
        use super::*;
        use core::prelude::v1::test;
        use super::super::imp;

        #[test]
        fn uri_roundtrip() {
            let p = PathBuf::from("/tmp/a b/ф#%1.txt");
            let u = imp::uri_encode(&p);
            assert!(u.starts_with("file:///tmp/a%20b/"));
            assert!(!u.contains(' ') && !u.contains('#'));
            assert_eq!(imp::uri_decode(&u), Some(p));
            assert_eq!(imp::uri_decode("file://localhost/x%2Fy"), Some(PathBuf::from("/x/y")));
            assert_eq!(imp::uri_decode("file://host/x"), None);
            assert_eq!(imp::uri_decode("file:///bad%zz"), None);
            assert_eq!(imp::uri_decode("http://x/y"), None);
        }

        #[test]
        fn parses_clipboard_formats() {
            let (p, cut) = imp::parse_gnome_files("cut\nfile:///a%20b\nfile:///c");
            assert!(cut);
            assert_eq!(p, vec![PathBuf::from("/a b"), PathBuf::from("/c")]);
            let (_, cut) = imp::parse_gnome_files("copy\nfile:///a");
            assert!(!cut);
            assert_eq!(imp::parse_uri_list("# c\r\nfile:///x\r\n\r\nfile:///y\r\n").len(), 2);
            let t = imp::parse_text_paths("/etc\nhello\nfile:///tmp/q%20z\n");
            assert_eq!(t, vec![PathBuf::from("/etc"), PathBuf::from("/tmp/q z")]);
            assert!(imp::parse_text_paths("/definitely/not/here\n/also missing").is_empty());
        }

        #[test]
        fn trash_moves_with_info_and_unique_names() {
            let d = tmp("trash");
            let root = d.join("Trash");
            let uid = unsafe { libc::getuid() };
            for _ in 0..2 {
                std::fs::write(d.join("f x.txt"), "1").unwrap();
                imp::trash_native(&d.join("f x.txt"), &root, uid).unwrap();
                assert!(!d.join("f x.txt").exists());
            }
            assert!(root.join("files/f x.txt").exists());
            assert!(root.join("files/f x (1).txt").exists());
            let info = std::fs::read_to_string(root.join("info/f x.txt.trashinfo")).unwrap();
            assert!(info.starts_with("[Trash Info]\nPath="));
            assert!(info.contains("f%20x.txt\nDeletionDate="));
            let date = info.lines().nth(2).unwrap().trim_start_matches("DeletionDate=");
            assert_eq!(date.len(), 19);
            assert_eq!(&date[10..11], "T");
            let _ = std::fs::remove_dir_all(d);
        }

        #[test]
        fn trash_keeps_symlink_target_and_dirs() {
            let d = tmp("trash-link");
            let root = d.join("Trash");
            std::fs::create_dir_all(d.join("real/sub")).unwrap();
            std::fs::write(d.join("real/sub/f"), "k").unwrap();
            std::os::unix::fs::symlink(d.join("real"), d.join("lnk")).unwrap();
            imp::trash_native(&d.join("lnk"), &root, 0).unwrap();
            assert!(d.join("real/sub/f").exists());
            assert!(std::fs::symlink_metadata(root.join("files/lnk")).unwrap().file_type().is_symlink());
            imp::trash_native(&d.join("real"), &root, 0).unwrap();
            assert!(root.join("files/real/sub/f").exists());
            let _ = std::fs::remove_dir_all(d);
        }

        #[test]
        fn permanent_delete_does_not_follow_symlinks() {
            let d = tmp("rm-link");
            std::fs::create_dir_all(d.join("real")).unwrap();
            std::fs::write(d.join("real/f"), "k").unwrap();
            std::os::unix::fs::symlink(d.join("real"), d.join("lnk")).unwrap();
            wait(run(FileOp::DeletePermanently, vec![d.join("lnk")], None)).unwrap();
            assert!(std::fs::symlink_metadata(d.join("lnk")).is_err());
            assert!(d.join("real/f").exists());
            let _ = std::fs::remove_dir_all(d);
        }

        #[test]
        fn links() {
            let d = tmp("links");
            std::fs::write(d.join("a.txt"), "x").unwrap();
            let src = vec![d.join("a.txt")];
            let kinds = link_kinds(&src, &d);
            assert!(kinds.contains(&LinkKind::Symbolic) && kinds.contains(&LinkKind::Hard));
            wait(make_links(LinkKind::Symbolic, src.clone(), d.clone())).unwrap();
            assert_eq!(std::fs::read_to_string(d.join("a (ссылка).txt")).unwrap(), "x");
            wait(make_links(LinkKind::Hard, src.clone(), d.clone())).unwrap();
            assert_eq!(std::fs::read_to_string(d.join("a (ссылка 2).txt")).unwrap(), "x");
            // Folders get no hard link.
            std::fs::create_dir(d.join("sub")).unwrap();
            assert_eq!(link_kinds(&[d.join("sub")], &d), vec![LinkKind::Symbolic]);
            let _ = std::fs::remove_dir_all(d);
        }

        #[test]
        fn splits_commands() {
            assert_eq!(split_command(r#"kitty --title "a b" {dir}"#), vec!["kitty", "--title", "a b", "{dir}"]);
        }

        #[test]
        fn streaming_open_batch_does_not_wait_for_slow_cloud_or_long_lived_apps() {
            use futures::channel::oneshot;
            use std::sync::{Arc, Mutex};
            use std::time::Duration;

            let (tx_cloud, rx_cloud) = oneshot::channel::<()>();
            let rx_cloud = Arc::new(Mutex::new(Some(rx_cloud)));
            let (tx_late_fail, rx_late_fail) = oneshot::channel::<Result<(), String>>();
            let rx_late_fail = Arc::new(Mutex::new(Some(rx_late_fail)));
            let (tx_late_ok, rx_late_ok) = oneshot::channel::<Result<(), String>>();
            let rx_late_ok = Arc::new(Mutex::new(Some(rx_late_ok)));
            let (tx_long_lived, rx_long_lived) = oneshot::channel::<Result<(), String>>();
            let rx_long_lived = Arc::new(Mutex::new(Some(rx_long_lived)));

            let paths = vec![
                PathBuf::from("/tmp/fast_fail.txt"),
                PathBuf::from("/tmp/slow_cloud.bin"),
                PathBuf::from("/tmp/long_app.png"),
                PathBuf::from("/tmp/late_ok.txt"),
                PathBuf::from("/tmp/late_fail.txt"),
            ];

            let (batch_tx, batch_rx) = std::sync::mpsc::channel();
            let added = Arc::new(Mutex::new(Vec::new()));
            let added_bg = added.clone();

            let worker = std::thread::spawn(move || {
                futures::executor::block_on(super::run_open_batch(
                    paths,
                    6,
                    Duration::from_millis(80),
                    move |p| {
                        let rx_cloud = rx_cloud.clone();
                        let rx_late_fail = rx_late_fail.clone();
                        let rx_late_ok = rx_late_ok.clone();
                        let rx_long_lived = rx_long_lived.clone();
                        async move {
                            match p.file_name().and_then(|s| s.to_str()) {
                                Some("fast_fail.txt") => super::OpenOutcome::Failed("immediate".into()),
                                Some("slow_cloud.bin") => {
                                    let rx = rx_cloud.lock().unwrap().take().unwrap();
                                    let _ = rx.await;
                                    super::OpenOutcome::Done
                                }
                                Some("long_app.png") => super::OpenOutcome::Running {
                                    rx: rx_long_lived.lock().unwrap().take().unwrap(),
                                    recent: Some(p),
                                },
                                Some("late_ok.txt") => super::OpenOutcome::Running {
                                    rx: rx_late_ok.lock().unwrap().take().unwrap(),
                                    recent: Some(p),
                                },
                                Some("late_fail.txt") => super::OpenOutcome::Running {
                                    rx: rx_late_fail.lock().unwrap().take().unwrap(),
                                    recent: Some(p),
                                },
                                _ => super::OpenOutcome::Done,
                            }
                        }
                    },
                    |d| async move {
                        let (t_tx, t_rx) = oneshot::channel();
                        std::thread::spawn(move || {
                            std::thread::sleep(d);
                            let _ = t_tx.send(());
                        });
                        let _ = t_rx.await;
                    },
                    move |p| added_bg.lock().unwrap().push(p),
                    move |msgs| {
                        let _ = batch_tx.send(msgs);
                    },
                ));
            });

            // Deliver one late failure and one late success while BOTH `slow_cloud.bin` download
            // and `long_app.png` remain unfinished.
            tx_late_ok.send(Ok(())).unwrap();
            tx_late_fail.send(Err("late-boom".into())).unwrap();

            // Both the immediate error and the late error must coalesce and arrive promptly,
            // WITHOUT waiting for either the slow cloud download or the long-lived app.
            let batch = batch_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("errors must stream without blocking on slow cloud download");
            assert_eq!(
                batch,
                vec![
                    ("fast_fail.txt".into(), "immediate".into()),
                    ("late_fail.txt".into(), "late-boom".into()),
                ]
            );
            assert_eq!(*added.lock().unwrap(), vec![PathBuf::from("/tmp/late_ok.txt")]);

            // Verify cumulative failure count when a second batch of failures arrives later.
            let mut failed_so_far = batch.len();
            let first_msg = super::open_failures_message_with_count(&batch, failed_so_far, 10).unwrap();
            assert!(first_msg.contains("2") && first_msg.contains("10"), "{first_msg}");

            // Now release the cloud download and fail the long-lived app later -> second batch.
            tx_cloud.send(()).unwrap();
            tx_long_lived.send(Err("late-2".into())).unwrap();
            let batch2 = batch_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("second failure batch must arrive");
            assert_eq!(batch2, vec![("long_app.png".into(), "late-2".into())]);
            failed_so_far += batch2.len();
            let second_msg = super::open_failures_message_with_count(&batch2, failed_so_far, 10).unwrap();
            assert!(second_msg.contains("3") && second_msg.contains("10"), "{second_msg}");

            worker.join().unwrap();
            assert_eq!(*added.lock().unwrap(), vec![PathBuf::from("/tmp/late_ok.txt")]);
        }
    }

    #[test]
    fn audit7_late_dest() {
        let d = tmp("audit7-late");
        let from = d.join("a");
        let to = d.join("b");
        std::fs::write(&from, "planned").unwrap();
        let j = job_with(FileOp::Copy, std::slice::from_ref(&from), &d, Conflict::Skip);
        j.set_paused(true);
        std::thread::scope(|s| {
            let work = s.spawn(|| queue::copy_file(&j, &from, &to, &mut [0u8; 32]));
            let started = std::time::Instant::now();
            let ready = loop {
                if std::fs::read_dir(&d)
                    .unwrap()
                    .flatten()
                    .any(|e| e.path().extension() == Some("part".as_ref()))
                {
                    break true;
                }
                if started.elapsed().as_secs() > 5 {
                    break false;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            };
            let wrote = std::fs::write(&to, "other");
            j.set_paused(false);
            let r = work.join().unwrap();
            wrote.unwrap();
            assert!(ready);
            assert!(r.is_err(), "late destination must fail with AlreadyExists instead of overwriting");
            assert_eq!(std::fs::read_to_string(&to).unwrap(), "other");
        });
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn audit9_merge_replace_undo_must_not_report_full_success_for_empty_source() {
        let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmp("audit9-replace");
        let from = d.join("src/box");
        let dst = d.join("dst");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(dst.join("box")).unwrap();
        std::fs::write(from.join("a"), "NEW").unwrap();
        std::fs::write(dst.join("box/a"), "OLD").unwrap();
        let sources = vec![from.clone()];
        let job = job_with(FileOp::Move, &sources, &dst, Conflict::Replace);
        let entry = run_job_undo(&job, &sources, &dst).unwrap().unwrap();
        let earlier = d.join("earlier");
        std::fs::create_dir(&earlier).unwrap();
        crate::history::record(crate::history::UndoEntry::NewFolder(earlier.clone()));
        crate::history::record(entry);
        assert!(crate::history::undo().is_err());
        assert!(!from.exists() && earlier.is_dir());
        assert_eq!(std::fs::read_to_string(dst.join("box/a")).unwrap(), "NEW");
        crate::history::undo().unwrap();
        assert!(!earlier.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn audit9_mixed_merge_undo_redo() {
        let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmp("audit9-mixed");
        let from = d.join("src/box");
        let dst = d.join("dst");
        std::fs::create_dir_all(from.join("empty")).unwrap();
        std::fs::create_dir_all(dst.join("box")).unwrap();
        std::fs::write(from.join("a"), "NEW").unwrap();
        std::fs::write(from.join("b"), "B").unwrap();
        std::fs::write(dst.join("box/a"), "OLD").unwrap();
        let other = d.join("src/other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::create_dir_all(dst.join("other")).unwrap();
        std::fs::write(other.join("c"), "C").unwrap();
        std::fs::write(dst.join("other/c"), "OLD").unwrap();
        let sources = vec![from.clone(), other.clone()];
        let job = job_with(FileOp::Move, &sources, &dst, Conflict::Replace);
        let entry = run_job_undo(&job, &sources, &dst).unwrap().unwrap();
        assert!(matches!(entry, crate::history::UndoEntry::Partial { replacements: 2, .. }));
        crate::history::record(entry);
        let msg = crate::history::undo().unwrap().message;
        assert!(!other.exists());
        assert_eq!(std::fs::read_to_string(dst.join("other/c")).unwrap(), "C");
        assert!(msg.contains("частично") || msg.contains("Partially"), "{msg}");
        assert_eq!(std::fs::read_to_string(from.join("b")).unwrap(), "B");
        assert!(from.join("empty").is_dir() && !from.join("a").exists());
        assert_eq!(std::fs::read_to_string(dst.join("box/a")).unwrap(), "NEW");
        crate::history::redo().unwrap();
        assert!(!from.exists() && dst.join("box/empty").is_dir());
        assert_eq!(std::fs::read_to_string(dst.join("box/b")).unwrap(), "B");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn audit8_partial_copy_manifest() {
        use crate::history::UndoEntry;
        let d = tmp("audit8-partial");
        let dst = d.join("dst");
        std::fs::create_dir_all(dst.join("b")).unwrap();
        std::fs::write(d.join("a"), "A").unwrap();
        std::fs::write(d.join("b"), "B").unwrap();
        let sources = vec![d.join("a"), d.join("b")];
        let job = job_with(FileOp::Copy, &sources, &dst, Conflict::Replace);
        let mut done = queue::Done::default();
        let r = queue::run_job_undo_into(&job, &sources, &dst, &mut done);
        assert!(r.is_err() && dst.join("a").is_file());
        std::fs::write(dst.join("a"), "new edit").unwrap();
        let entries = done.entries();
        let guarded = matches!(entries.as_slice(), [UndoEntry::CopyManifest { files, .. }] if files.len() == 1 && !files[0].unchanged_on_disk());
        let _ = std::fs::remove_dir_all(&d);
        assert!(guarded, "partial operation must record version, not only path: {entries:?}");
    }

    #[test]
    fn audit8_empty_merge_undo() {
        let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmp("audit8-empty");
        let from = d.join("src/box");
        let dst = d.join("dst");
        std::fs::create_dir_all(from.join("empty")).unwrap();
        std::fs::create_dir_all(dst.join("box")).unwrap();
        let sources = vec![from.clone()];
        let job = job_with(FileOp::Move, &sources, &dst, Conflict::Skip);
        let entry = run_job_undo(&job, &sources, &dst).unwrap();
        assert!(!from.exists() && dst.join("box/empty").is_dir());
        let entry = entry.expect("empty directory move must produce undo entry");

        // Undo restores src/box/empty and removes newly created empty dst/box/empty, keeping dst/box.
        crate::history::record(entry);
        crate::history::undo().unwrap();
        assert!(from.join("empty").is_dir(), "undo must restore pruned empty source dir");
        assert!(!dst.join("box/empty").exists(), "undo must remove newly created empty dest dir");
        assert!(dst.join("box").is_dir(), "pre-existing dest dir must stay");

        // Redo moves it back cleanly.
        crate::history::redo().unwrap();
        assert!(!from.exists() && dst.join("box/empty").is_dir(), "redo must replay empty merge");

        // Foreign file placed inside dst/box/empty before undo must NOT be deleted on undo.
        std::fs::write(dst.join("box/empty/keep.txt"), "foreign").unwrap();
        crate::history::undo().unwrap();
        assert!(from.join("empty").is_dir());
        assert_eq!(std::fs::read_to_string(dst.join("box/empty/keep.txt")).unwrap(), "foreign");

        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn audit7_merge_undo() {
        let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmp("audit7-merge");
        let from = d.join("src/box");
        let dst = d.join("dst");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(dst.join("box")).unwrap();
        std::fs::write(from.join("a"), "A").unwrap();
        std::fs::write(dst.join("box/b"), "B").unwrap();
        let src = vec![from.clone()];
        let j = job_with(FileOp::Move, &src, &dst, Conflict::Skip);
        let mut done = queue::Done::default();
        let u = queue::run_job_undo_into(&j, &src, &dst, &mut done).unwrap();
        assert!(dst.join("box/a").exists());
        assert!(dst.join("box/b").exists());
        let entry = u.expect("successful merge Move must record Undo entry");
        crate::history::record(entry);
        let _ = crate::history::undo().expect("undo of merged Move must restore a");
        assert_eq!(std::fs::read_to_string(from.join("a")).unwrap(), "A");
        assert!(!dst.join("box/a").exists());
        assert_eq!(std::fs::read_to_string(dst.join("box/b")).unwrap(), "B");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn copy_manifest_undo_preserves_edited_and_added_files() {
        let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmp("copy-manifest-undo");
        let src = d.join("src/folder");
        let dst = d.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("untouched.txt"), b"same").unwrap();
        std::fs::write(src.join("edited.txt"), b"orig").unwrap();

        let sources = vec![src.clone()];
        let j = job_with(FileOp::Copy, &sources, &dst, Conflict::Skip);
        let entry = run_job_undo(&j, &sources, &dst).unwrap().expect("CopyManifest recorded");

        std::fs::write(dst.join("folder/edited.txt"), b"user-edits!").unwrap();
        std::fs::write(dst.join("folder/new_doc.txt"), b"brand-new").unwrap();

        crate::history::record(entry);
        let res = crate::history::undo().expect("undo must succeed while preserving user changes");
        assert!(res.message.contains("сохранены") || res.message.contains("kept"), "{}", res.message);
        assert!(!dst.join("folder/untouched.txt").exists(), "unmodified copy must be trashed");
        assert_eq!(std::fs::read(dst.join("folder/edited.txt")).unwrap(), b"user-edits!");
        assert_eq!(std::fs::read(dst.join("folder/new_doc.txt")).unwrap(), b"brand-new");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn archive_reopen_preserves_edits_in_first_working_copy() {
        let d = tmp("arc-reopen");
        let arc = d.join("sample.zip");
        {
            let f = std::fs::File::create(&arc).unwrap();
            let mut z = zip::ZipWriter::new(f);
            z.start_file("note.txt", zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut z, b"archive-v1").unwrap();
            z.finish().unwrap();
        }
        let virtual_path = arc.join("note.txt");
        let (first, from_arc1) = super::prepare_open_target(&virtual_path).unwrap();
        assert!(from_arc1);
        assert_eq!(std::fs::read(&first).unwrap(), b"archive-v1");

        std::fs::write(&first, b"user-saved-edit").unwrap();

        let (second, from_arc2) = super::prepare_open_target(&virtual_path).unwrap();
        assert!(from_arc2);
        assert_ne!(first, second, "reopening after edit must use a new working copy");
        assert_eq!(std::fs::read(&first).unwrap(), b"user-saved-edit", "previous edits must survive");
        assert_eq!(std::fs::read(&second).unwrap(), b"archive-v1");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn audit7_skipped_dir() {
        let d = tmp("audit7-skip");
        let from = d.join("src/test");
        let dst = d.join("dst");
        std::fs::create_dir_all(from.join("sub")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("test"), "mine").unwrap();
        let src = vec![from.clone()];
        let job = job_with(FileOp::Move, &src, &dst, Conflict::Skip);
        let _ = run_job_undo(&job, &src, &dst).unwrap();
        assert!(from.join("sub").exists(), "skipped folder subtree must not be pruned by Move cleanup");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn move_preserves_equal_length_modified_source() {
        let d = tmp("move-src-modified");
        let from = d.join("doc.txt");
        let to = d.join("dst.txt");
        std::fs::write(&from, b"AAAA").unwrap();
        let old_mtime = std::fs::metadata(&from).unwrap().modified().unwrap();
        let j = job_with(FileOp::Move, std::slice::from_ref(&from), &d, Conflict::Replace);
        // Copy AAAA completely, then overwrite `from` in place with equal-length BBBB keeping identical mtime
        // (even within the same filesystem timestamp tick): SHA-256 verification must reject unlinking `from`.
        let same = queue::copy_then_check_source_for_move_test(&j, &from, &to, || {
            std::fs::write(&from, b"BBBB").unwrap();
            let _ = std::fs::File::options().write(true).open(&from).unwrap().set_modified(old_mtime);
        });
        assert!(!same, "source_still_matches must reject equal-length modified source before Move unlink");
        assert_eq!(std::fs::read(&from).unwrap(), b"BBBB", "newer source bytes must survive");
        assert_eq!(std::fs::read(&to).unwrap(), b"AAAA", "copied bytes remain intact at destination");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_replace_keeps_old_target_when_link_cannot_be_replaced() {
        let d = tmp("symlink-replace-safe");
        let src = d.join("src_link");
        let dst = d.join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        let existing_dir = dst.join("src_link");
        std::fs::create_dir_all(&existing_dir).unwrap();
        std::fs::write(existing_dir.join("keep.txt"), b"keep").unwrap();
        std::os::unix::fs::symlink("/nonexistent/target", &src).unwrap();

        let srcs = vec![src.clone()];
        let j = job_with(FileOp::Copy, &srcs, &dst, Conflict::Replace);
        let res = run_job_undo(&j, &srcs, &dst);
        assert!(res.is_err());
        assert_eq!(std::fs::read(existing_dir.join("keep.txt")).unwrap(), b"keep");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn disk_queue_serializes_same_disk_and_allows_parallel_other_disks() {
        use std::sync::atomic::Ordering;
        let sched = DiskScheduler::new();
        configure_queue(true, true, 1);
        let j1 = new_job(FileOp::Copy, &[], PathBuf::from("C:\\dest"));
        let j2 = new_job(FileOp::Copy, &[], PathBuf::from("C:\\dest2"));
        let j3 = new_job(FileOp::Copy, &[], PathBuf::from("D:\\dest"));

        let g1 = sched.acquire(vec!["drive:C".into()], &j1).unwrap();
        // Different disk acquires immediately without blocking.
        let g3 = sched.acquire(vec!["drive:D".into()], &j3).unwrap();
        assert!(!j3.queued.load(Ordering::Relaxed));

        // Same disk blocks until g1 is released; cancelling unblocks cleanly.
        j2.cancel.store(true, Ordering::Relaxed);
        assert!(sched.acquire(vec!["drive:C".into()], &j2).is_none());

        drop(g1);
        drop(g3);
        let j2b = new_job(FileOp::Copy, &[], PathBuf::from("C:\\dest2"));
        assert!(sched.acquire(vec!["drive:C".into()], &j2b).is_some());
    }

    #[test]
    fn mtp_space_precheck_handles_known_unknown_and_boundaries() {
        assert!(super::check_mtp_space(0, None).is_ok());
        assert!(super::check_mtp_space(1024, None).is_ok());
        assert!(super::check_mtp_space(0, Some(0)).is_ok());
        assert!(super::check_mtp_space(100, Some(100)).is_ok());
        assert!(super::check_mtp_space(100, Some(101)).is_ok());
        let err = super::check_mtp_space(101, Some(100)).unwrap_err();
        assert!(
            err.contains("Недостаточно места") || err.contains("Not enough space"),
            "unexpected error: {err}"
        );
        assert!(super::check_mtp_space(1, Some(0)).is_err());
    }

    #[test]
    fn mtp_scan_local_source_totals_sums_tree_and_respects_cancel() {
        use std::sync::atomic::AtomicBool;
        let d = tmp("mtp-scan");
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("a.bin"), vec![0u8; 120]).unwrap();
        std::fs::write(d.join("sub/b.bin"), vec![0u8; 80]).unwrap();

        let cancel = AtomicBool::new(false);
        let sources = vec![d.clone(), PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\phone")];
        let (bytes, files) = super::scan_local_source_totals(&sources, &cancel);
        assert_eq!(bytes, 200);
        assert_eq!(files, 2);

        let cancelled = AtomicBool::new(true);
        let (bytes_c, files_c) = super::scan_local_source_totals(&sources, &cancelled);
        assert_eq!((bytes_c, files_c), (0, 0));

        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn mtp_map_shell_progress_scales_and_clamps() {
        assert_eq!(super::map_shell_progress(1000, 0, 50), None);
        assert_eq!(super::map_shell_progress(1000, 100, 25), Some((250, 1000)));
        assert_eq!(super::map_shell_progress(1000, 100, 150), Some((1000, 1000)));
        assert_eq!(super::map_shell_progress(0, 500, 125), Some((125, 500)));
        assert_eq!(super::map_shell_progress(0, 500, 999), Some((500, 500)));
    }

    #[test]
    fn mtp_partial_tracker_cleans_only_newly_created_aborted_items() {
        let mut tracker = super::MtpPartialTracker::default();
        // 1. Pre-existing file overwritten and cancelled -> NEVER cleaned up.
        tracker.on_pre_item("existing.jpg", true);
        tracker.on_post_item(false, Some("existing.jpg"));
        assert!(tracker.finish(true).is_empty());

        // 2. Pre-existing file still in-flight when aborted -> NEVER cleaned up.
        tracker.on_pre_item("existing2.jpg", true);
        assert!(tracker.finish(true).is_empty());

        // 3. First new file succeeds, second new file fails with newly_created -> only second cleaned.
        tracker.on_pre_item("done.jpg", false);
        tracker.on_post_item(true, Some("done.jpg"));
        tracker.on_pre_item("partial_fallback.jpg", false);
        tracker.on_post_item(false, Some("partial_created.jpg"));
        assert_eq!(tracker.finish(true), vec!["partial_created.jpg"]);

        // 4. New file still in-flight when UpdateProgress returns E_ABORT -> cleaned up via fallback.
        tracker.on_pre_item("mid_flight.mp4", false);
        assert_eq!(tracker.finish(true), vec!["mid_flight.mp4"]);

        // 5. Normal completion with no errors -> nothing cleaned up.
        tracker.on_pre_item("clean.txt", false);
        tracker.on_post_item(true, Some("clean.txt"));
        assert!(tracker.finish(false).is_empty());
    }
}
