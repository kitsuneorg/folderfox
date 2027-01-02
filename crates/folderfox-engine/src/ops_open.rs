//! Opening files with their default programs, alone or in batches.

use super::*;

pub fn open(path: &Path) -> Result<(), String> {
    open_with(path, imp::open)
}

/// Cap concurrent bulk file-open launches so opening dozens of files never floods threads/processes.
const MAX_CONCURRENT_OPENS: usize = 6;

pub(super) enum OpenOutcome {
    Done,
    Failed(String),
    #[cfg(not(windows))]
    Running {
        rx: futures::channel::oneshot::Receiver<Result<(), String>>,
        recent: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum BatchCategory {
    Audio,
    Video,
    Image,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OpenBatchGroup {
    Single(PathBuf),
    Multi(Vec<PathBuf>),
}

/// Classifies a local regular file into a multi-file open category so players
/// and viewers receive a playlist instead of N separate windows.
fn batch_open_category(path: &Path) -> Option<BatchCategory> {
    if crate::cloud_vfs::is_cloud(path)
        || crate::fs::archive::split(path).is_some_and(|(_, inner)| !inner.is_empty())
    {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp3" | "flac" | "wav" | "ogg" | "oga" | "opus" | "m4a" | "aac" | "wma" | "aiff"
        | "aif" | "alac" | "ape" | "mka" | "wv" | "mpc" | "mid" | "midi" => {
            Some(BatchCategory::Audio)
        }
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "wmv" | "flv" | "ts" | "mts"
        | "m2ts" | "mpg" | "mpeg" | "3gp" | "ogv" | "vob" => Some(BatchCategory::Video),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "heic" | "heif"
        | "avif" | "jxl" | "svg" => Some(BatchCategory::Image),
        _ => None,
    }
}

/// Groups local media files of the same category (preserving original selection
/// order within each group) while leaving cloud items, archive members, and
/// other file types as single-file launches.
fn group_open_paths(paths: &[PathBuf]) -> Vec<OpenBatchGroup> {
    if paths.len() <= 1 {
        return paths.iter().cloned().map(OpenBatchGroup::Single).collect();
    }
    let mut groups: Vec<OpenBatchGroup> = Vec::with_capacity(paths.len());
    let mut cat_slot: std::collections::HashMap<BatchCategory, usize> =
        std::collections::HashMap::new();
    for path in paths {
        if let Some(cat) = batch_open_category(path) {
            if let Some(&idx) = cat_slot.get(&cat) {
                if let Some(group) = groups.get_mut(idx) {
                    match group {
                        OpenBatchGroup::Single(first) => {
                            let first = std::mem::take(first);
                            *group = OpenBatchGroup::Multi(vec![first, path.clone()]);
                        }
                        OpenBatchGroup::Multi(items) => items.push(path.clone()),
                    }
                }
            } else {
                cat_slot.insert(cat, groups.len());
                groups.push(OpenBatchGroup::Single(path.clone()));
            }
        } else {
            groups.push(OpenBatchGroup::Single(path.clone()));
        }
    }
    groups
}

/// Resolves cloud items and opens `paths` with bounded concurrency. Local media
/// files sharing a category (audio/video/image) are passed together in a single
/// opener invocation where supported. Both initial launch failures and (on
/// Linux) late opener completions go to `on_failed` immediately while burst
/// errors are coalesced. Run it on a background executor; `make_timer` sleeps
/// there.
pub async fn open_batch<TimerFn, TimerFut, BatchFn>(paths: Vec<PathBuf>, make_timer: TimerFn, mut on_failed: BatchFn)
where
    TimerFn: Fn(std::time::Duration) -> TimerFut,
    TimerFut: std::future::Future<Output = ()>,
    BatchFn: FnMut(Vec<(String, String)>),
{
    let groups = group_open_paths(&paths);
    let mut singles = Vec::new();
    let mut multis = Vec::new();
    for group in groups {
        match group {
            OpenBatchGroup::Single(p) => singles.push(p),
            OpenBatchGroup::Multi(ps) => multis.push(ps),
        }
    }
    for group in multis {
        let failures = open_group_for_report(group).await;
        if !failures.is_empty() {
            on_failed(failures);
        }
    }
    if !singles.is_empty() {
        run_open_batch(
            singles,
            MAX_CONCURRENT_OPENS,
            std::time::Duration::from_millis(350),
            |path| async move { open_for_report(&path).await },
            make_timer,
            |p| crate::recent_files::add(&p),
            on_failed,
        )
        .await;
    }
}

async fn open_group_for_report(paths: Vec<PathBuf>) -> Vec<(String, String)> {
    let (tx, rx) = futures::channel::oneshot::channel();
    let thread_paths = paths.clone();
    if let Err(e) = std::thread::Builder::new().spawn(move || {
        let res = open_group_sync(&thread_paths);
        let _ = tx.send(res);
    }) {
        return paths
            .iter()
            .map(|p| (crate::fs::display_name(p), e.to_string()))
            .collect();
    }
    match rx.await {
        Ok(failures) => failures,
        Err(e) => paths
            .iter()
            .map(|p| (crate::fs::display_name(p), e.to_string()))
            .collect(),
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn open_group_sync(paths: &[PathBuf]) -> Vec<(String, String)> {
    use std::process::{Command, Stdio};
    // `gio open` natively accepts multiple paths and dispatches via the
    // desktop default app's %F/%U Exec field so players open a playlist.
    let spawn = Command::new("gio")
        .arg("open")
        .arg("--")
        .args(paths)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match spawn {
        Ok(mut child) => {
            let status = child.wait();
            match status {
                Ok(st) if st.success() => {
                    for p in paths {
                        crate::recent_files::add(p);
                    }
                    Vec::new()
                }
                Ok(st) => {
                    let msg = match st.code() {
                        Some(code) => crate::i18n::trf("gio open завершился с кодом {}", &[&code]),
                        None => tr("прервано").to_string(),
                    };
                    paths
                        .iter()
                        .map(|p| (crate::fs::display_name(p), msg.clone()))
                        .collect()
                }
                Err(e) => paths
                    .iter()
                    .map(|p| (crate::fs::display_name(p), e.to_string()))
                    .collect(),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => open_group_individually(paths),
        Err(e) => paths
            .iter()
            .map(|p| (crate::fs::display_name(p), e.to_string()))
            .collect(),
    }
}

#[cfg(target_os = "macos")]
fn open_group_sync(paths: &[PathBuf]) -> Vec<(String, String)> {
    match crate::macos::open(&[], paths) {
        Ok(()) => {
            for p in paths {
                crate::recent_files::add(p);
            }
            Vec::new()
        }
        Err(e) => paths
            .iter()
            .map(|p| (crate::fs::display_name(p), e.clone()))
            .collect(),
    }
}

#[cfg(windows)]
fn open_group_sync(paths: &[PathBuf]) -> Vec<(String, String)> {
    // ShellExecuteW only takes a single file per call, so fall back to per-file opens.
    open_group_individually(paths)
}

#[cfg(not(target_os = "macos"))]
fn open_group_individually(paths: &[PathBuf]) -> Vec<(String, String)> {
    let mut failures = Vec::new();
    for p in paths {
        if let Err(e) = open(p) {
            failures.push((crate::fs::display_name(p), e));
        }
    }
    failures
}

/// Streams bounded-concurrency launches together with late opener outcomes:
/// - Immediate and late errors coalesce over `debounce` and flush via `on_batch`
///   without blocking on slow cloud downloads or long-lived apps.
/// - Clean late exits invoke `on_success(path)` immediately.
pub(super) async fn run_open_batch<OpenFn, OpenFut, TimerFn, TimerFut, SuccessFn, BatchFn>(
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
type OpenArcCache = std::collections::HashMap<(PathBuf, String), (PathBuf, queue::FileStamp, queue::FileStamp)>;
static OPEN_ARC_CACHE: std::sync::Mutex<Option<OpenArcCache>> = std::sync::Mutex::new(None);

/// Resolves archive members into a private temp folder, returning `(local_path, from_archive)`.
/// Reuses an existing extracted file only when it is completely unmodified; otherwise extracts
/// into a fresh unique directory so edits saved by an external editor are never erased.
pub(super) fn prepare_open_target(path: &Path) -> Result<(PathBuf, bool), String> {
    if let Some((arc, inner)) = crate::fs::archive::split(path).filter(|(_, i)| !i.is_empty()) {
        let key = (arc.clone(), inner.clone());
        let source_stamp = || std::fs::metadata(&arc).ok().filter(|m| m.is_file()).map(|m| queue::FileStamp::of(&m));
        let before = source_stamp();
        let hit = OPEN_ARC_CACHE.lock().unwrap_or_else(|e| e.into_inner())
            .as_ref().and_then(|m| m.get(&key).cloned());
        if let Some((cached, source, extracted)) = hit
            && before.as_ref() == Some(&source)
            && let Ok(meta) = std::fs::symlink_metadata(&cached)
            && meta.is_file() && queue::FileStamp::of(&meta) == extracted
        {
            return Ok((cached, true));
        }
        let seq = OPEN_ARC_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = open_temp_dir(&arc.to_string_lossy(), &inner).join(format!("{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let out = crate::fs::archive::extract(&arc, &inner, &dir)?;
        if let Some(source) = before
            && source_stamp().as_ref() == Some(&source)
            && let Ok(meta) = std::fs::symlink_metadata(&out)
        {
            let mut g = OPEN_ARC_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let map = g.get_or_insert_with(std::collections::HashMap::new);
            if map.len() >= 256 { map.clear(); }
            map.insert(key, (out.clone(), source, queue::FileStamp::of(&meta)));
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
pub fn open_failures_message_with_count(failed: &[(String, String)], failed_total: usize, total: usize) -> Option<String> {
    use crate::i18n::{say, trf};
    let (name, e) = failed.first()?;
    Some(if total == 1 {
        trf("Не удалось открыть {}: {}", &[name, &say(e)])
    } else {
        trf("Не открыто {} из {}. {}: {}", &[&failed_total, &total, name, &say(e)])
    })
}

#[cfg(test)]
pub(super) fn open_failures_message(failed: &[(String, String)], total: usize) -> Option<String> {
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

#[cfg(test)]
mod batch_group_tests {
    use super::*;

    #[test]
    fn single_file_stays_single() {
        let paths = vec![PathBuf::from("/tmp/a.mp3")];
        assert_eq!(group_open_paths(&paths), vec![OpenBatchGroup::Single(paths[0].clone())]);
    }

    #[test]
    fn groups_same_media_category_preserving_order() {
        let paths = vec![
            PathBuf::from("/tmp/1.MP3"),
            PathBuf::from("/tmp/cover.jpg"),
            PathBuf::from("/tmp/2.flac"),
            PathBuf::from("/tmp/notes.txt"),
            PathBuf::from("/tmp/3.wav"),
            PathBuf::from("/tmp/clip.mp4"),
            PathBuf::from("/tmp/back.png"),
            PathBuf::from("/tmp/clip2.mkv"),
        ];
        assert_eq!(
            group_open_paths(&paths),
            vec![
                OpenBatchGroup::Multi(vec![
                    PathBuf::from("/tmp/1.MP3"),
                    PathBuf::from("/tmp/2.flac"),
                    PathBuf::from("/tmp/3.wav"),
                ]),
                OpenBatchGroup::Multi(vec![
                    PathBuf::from("/tmp/cover.jpg"),
                    PathBuf::from("/tmp/back.png"),
                ]),
                OpenBatchGroup::Single(PathBuf::from("/tmp/notes.txt")),
                OpenBatchGroup::Multi(vec![
                    PathBuf::from("/tmp/clip.mp4"),
                    PathBuf::from("/tmp/clip2.mkv"),
                ]),
            ]
        );
    }

    #[test]
    fn unknown_and_non_media_extensions_stay_individual() {
        let paths = vec![PathBuf::from("/tmp/a.txt"), PathBuf::from("/tmp/b.txt")];
        assert_eq!(
            group_open_paths(&paths),
            vec![
                OpenBatchGroup::Single(PathBuf::from("/tmp/a.txt")),
                OpenBatchGroup::Single(PathBuf::from("/tmp/b.txt")),
            ]
        );
    }
}
