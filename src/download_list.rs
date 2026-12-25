//! Every download of the plugins, running and over: what the "Загрузки" tab
//! shows. Those that are over are kept in `downloads.json` of the settings
//! folder; the running ones come back from the plugin itself after a start.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use folderfox_plugin::Phase;
use serde::{Deserialize, Serialize};

use crate::ops::Job;

/// Downloads that are over and still listed.
const MOST: usize = 500;
/// Parts of a file drawn at most.
const MAP: usize = 64;
/// Speeds remembered for the graph, one a second.
const SPEEDS: usize = 60;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub plugin: String,
    pub id: String,
    pub title: String,
    pub dest: PathBuf,
    pub file: Option<PathBuf>,
    /// The plugin reported a verified local video that can be watched while running.
    #[serde(default)]
    pub streamable: bool,
    pub link: String,
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
    pub error: String,
    /// What the plugin told at the end, "SHA-256 matches".
    pub note: String,
    /// For the plugin: how to do it again.
    pub again: String,
    /// Seconds since 1970.
    pub ended: u64,
    #[serde(skip)]
    pub rate: u64,
    #[serde(skip)]
    pub links: u32,
    #[serde(skip)]
    pub map: Vec<u8>,
    #[serde(skip)]
    pub speeds: Vec<u64>,
    #[serde(skip)]
    pub sampled: Option<Instant>,
    #[serde(skip)]
    pub job: Option<Arc<Job>>,
}

impl Row {
    pub fn key(&self) -> Key {
        (self.plugin.clone(), self.id.clone())
    }

    /// How much is done, 0..1; unknown for some.
    pub fn share(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.done as f32 / self.total as f32).min(1.))
    }
}

/// Plugin and its name for the download.
pub type Key = (String, String);

/// Newest first.
static ROWS: Mutex<Vec<Arc<Row>>> = Mutex::new(Vec::new());
static ON: AtomicBool = AtomicBool::new(false);
static UNSAVED: AtomicBool = AtomicBool::new(false);
static REVISION: AtomicU64 = AtomicU64::new(0);

fn rows() -> MutexGuard<'static, Vec<Arc<Row>>> {
    ROWS.lock().unwrap_or_else(|e| e.into_inner())
}

fn changed() {
    REVISION.fetch_add(1, Ordering::Relaxed);
}

/// Grows with every change of the list.
pub fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

fn file() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("downloads.json"))
}

/// Reads what is kept. Called once, before the plugins start.
pub fn load() {
    if let Some(f) = file().filter(|f| f.exists()) {
        let mut kept: Vec<Row> = crate::util::load_json_resilient(&f);
        kept.retain(|r| r.phase.is_over());
        rows().extend(kept.into_iter().map(Arc::new));
        changed();
    }
}

/// Switched off, nothing new gets into the list.
pub fn switch(on: bool) {
    if ON.swap(on, Ordering::Relaxed) != on && !on {
        rows().retain(|r| r.phase.is_over());
        changed();
    }
}

/// Writes the list when it has changed.
pub fn save() {
    if !UNSAVED.swap(false, Ordering::Relaxed) {
        return;
    }
    let rows: Vec<Arc<Row>> = rows().iter().filter(|r| r.phase.is_over()).cloned().collect();
    let kept: Vec<&Row> = rows.iter().map(|r| &**r).collect();
    if let Some(f) = file() {
        // Links may hold keys: only for the user's own eyes.
        let _ = crate::util::write_json_atomic(&f, &kept, true);
    }
}

pub fn is_empty() -> bool {
    rows().is_empty()
}

pub fn all() -> Vec<Arc<Row>> {
    rows().clone()
}

/// A plugin told about a download.
pub fn update(plugin: &str, state: &folderfox_plugin::Job, job: &Arc<Job>) {
    if ON.load(Ordering::Relaxed) {
        // Check path confinement outside `ROWS` so a sleeping/slow disk never
        // stalls UI readers calling `download_list::all()`.
        let file = state.file.clone().filter(|f| confined_file(f, &state.dest));
        put_with_file(&mut rows(), plugin, state, job, file);
        if state.phase.is_over() {
            UNSAVED.store(true, Ordering::Relaxed);
        }
        changed();
    }
}

#[allow(dead_code)]
fn put(rows: &mut Vec<Arc<Row>>, plugin: &str, state: &folderfox_plugin::Job, job: &Arc<Job>) {
    let file = state.file.clone().filter(|f| confined_file(f, &state.dest));
    put_with_file(rows, plugin, state, job, file);
}

fn put_with_file(
    rows: &mut Vec<Arc<Row>>,
    plugin: &str,
    state: &folderfox_plugin::Job,
    job: &Arc<Job>,
    file: Option<PathBuf>,
) {
    let at = rows.iter().position(|r| r.id == state.id && r.plugin == plugin);
    let over = state.phase.is_over();
    let mut row = match at {
        // Begun once more: on top again.
        Some(i) if rows[i].phase.is_over() && !over => {
            Row { speeds: Vec::new(), ..Arc::unwrap_or_clone(rows.remove(i)) }
        }
        Some(i) => Arc::unwrap_or_clone(std::mem::take(&mut rows[i])),
        None => Row::default(),
    };
    let fresh = rows.iter().all(|r| !r.id.is_empty());
    let short = |s: &str, most: usize| s.chars().take(most).collect::<String>();
    // A cut link or order would be a wrong one.
    let whole = |s: &str, most: usize| if s.len() <= most { s.to_string() } else { String::new() };
    (row.plugin, row.id) = (plugin.into(), state.id.clone());
    row.title = short(&state.title, 300);
    row.dest = state.dest.clone();
    row.file = file;
    row.streamable = state.streamable
        && state.phase == Phase::Running
        && row.file.as_deref().is_some_and(|f| !crate::fs::is_network(f));
    row.link = whole(&state.link, 8 << 10);
    row.phase = state.phase;
    (row.done, row.total) = (state.done, state.total);
    (row.note, row.error) = (short(&state.note, 300), short(&state.error, 1000));
    row.again = whole(&state.again, 64 << 10);
    row.links = state.links;
    row.map = state.map.iter().take(MAP).map(|p| (*p).min(100)).collect();
    row.rate = if state.phase == Phase::Running { state.rate } else { 0 };
    if over {
        row.ended = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        row.job = None;
    } else {
        row.job = Some(job.clone());
        if row.sampled.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            row.sampled = Some(Instant::now());
            row.speeds.push(row.rate);
            let extra = row.speeds.len().saturating_sub(SPEEDS);
            row.speeds.drain(..extra);
        }
    }
    if fresh {
        rows.insert(0, Arc::new(row));
    } else if let Some(hole) = rows.iter_mut().find(|r| r.id.is_empty()) {
        *hole = Arc::new(row);
    }
    let mut over = 0;
    rows.retain(|r| {
        over += usize::from(r.phase.is_over());
        !r.phase.is_over() || over <= MOST
    });
}

/// The button opens it: nothing outside of where the download went, and no
/// symlink/reparse escape when a local path already exists. Network targets
/// (UNC, mapped drives, SMB/NFS, GVFS) stay lexically confined without calling
/// `canonicalize` on remote filesystems.
fn confined_file(f: &std::path::Path, dest: &std::path::Path) -> bool {
    let up = f.components().any(|c| c == std::path::Component::ParentDir);
    if !f.is_absolute() || up || !crate::util::path_starts_with(f, dest) {
        return false;
    }
    if crate::fs::is_network(f) {
        return true;
    }
    if std::fs::symlink_metadata(f).is_ok_and(|m| m.file_type().is_symlink()) {
        return false;
    }
    if let (Ok(real_f), Ok(real_dest)) = (std::fs::canonicalize(f), std::fs::canonicalize(dest))
        && (!real_f.starts_with(&real_dest) || real_f == real_dest)
    {
        return false;
    }
    true
}

/// The plugin has ended. What ran is in its own list for the next time.
pub fn lost(job: &Arc<Job>) {
    rows().retain(|r| r.job.as_ref().is_none_or(|j| !Arc::ptr_eq(j, job)));
    changed();
}

/// Takes a download that is over off the list. Its file stays.
pub fn remove(key: &Key) {
    let mut gone = None;
    rows().retain(|r| {
        let hit = r.phase.is_over() && r.plugin == key.0 && r.id == key.1;
        if hit {
            gone = Some(r.clone());
        }
        !hit
    });
    if let Some(row) = gone {
        forget(vec![row]);
    }
}

/// Takes all that are over off the list.
pub fn clear() {
    let mut gone = Vec::new();
    rows().retain(|r| {
        if r.phase.is_over() {
            gone.push(r.clone());
        }
        !r.phase.is_over()
    });
    forget(gone);
}

fn forget(gone: Vec<Arc<Row>>) {
    UNSAVED.store(true, Ordering::Relaxed);
    changed();
    // Only one that did not end well has left something to go on with.
    let orders: Vec<_> = gone
        .into_iter()
        .filter(|r| r.phase == Phase::Failed && !r.again.is_empty())
        .map(|r| (r.plugin.clone(), folderfox_plugin::ToPlugin::Forget { item: r.again.clone() }))
        .collect();
    if !orders.is_empty() {
        std::thread::spawn(move || {
            for (plugin, order) in orders {
                let _ = crate::plugins::send(&plugin, order);
            }
        });
    }
}

/// Does a download once more, from `link` when it is not empty. Starts the
/// plugin when it does not run: not for the UI thread.
pub fn again(key: &Key, link: &str) -> Result<(), String> {
    let item = rows().iter().find(|r| r.plugin == key.0 && r.id == key.1).map(|r| r.again.clone());
    let Some(item) = item.filter(|i| !i.is_empty()) else { return Ok(()) };
    crate::plugins::send(&key.0, folderfox_plugin::ToPlugin::Again { item, link: link.into() })
}

/// Development aid: rows for screenshots.
pub fn show_samples(dest: &std::path::Path) {
    let job = |id: &str, title: &str, phase, done, total| folderfox_plugin::Job {
        id: id.into(),
        title: title.into(),
        dest: dest.into(),
        phase,
        done,
        total,
        link: format!("https://example.org/{title}"),
        again: "{}".into(),
        ..Default::default()
    };
    let mut list = [
        job("5", "lecture.mp4", Phase::Failed, 88 << 20, 310 << 20),
        job("4", "photos.zip", Phase::Done, 45 << 20, 45 << 20),
        job("3", "manual.pdf", Phase::Queued, 0, 0),
        job("2", "fedora-workstation.iso", Phase::Paused, 900 << 20, 2300 << 20),
        job("1", "debian-13.2.0-amd64-netinst.iso", Phase::Running, 292 << 20, 680 << 20),
    ];
    list[0].error = "403".into();
    list[1].file = Some(dest.join("photos.zip"));
    list[1].note = "SHA-256 ✓".into();
    list[4].rate = 12_400_000;
    list[4].links = 6;
    list[4].note = "12 MB/s · 0:33".into();
    list[4].map = (0..32u8).map(|i| [100, 100, 60, 20, 0][(i % 8).min(4) as usize]).collect();
    let mut rows = rows();
    for state in &list {
        put(&mut rows, "sample", state, &crate::ops::plugin_job(dest.into()));
    }
    for (i, row) in rows.iter_mut().enumerate() {
        Arc::make_mut(row).speeds = (0..60).map(|s| if i == 0 { 9_000_000 + (s * 37 % 11) * 400_000 } else { 0 }).collect();
    }
    drop(rows);
    crate::ops::JOBS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    changed();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(id: &str, phase: Phase) -> folderfox_plugin::Job {
        folderfox_plugin::Job { id: id.into(), title: id.into(), phase, rate: 7, ..Default::default() }
    }

    fn job() -> Arc<Job> {
        let job = crate::ops::plugin_job(PathBuf::new());
        crate::ops::JOBS.lock().unwrap_or_else(|e| e.into_inner()).retain(|j| j.id != job.id);
        job
    }

    #[test]
    fn a_download_keeps_its_row() {
        let (mut rows, job) = (Vec::new(), job());
        put(&mut rows, "p", &state("a", Phase::Running), &job);
        put(&mut rows, "p", &state("b", Phase::Running), &job);
        put(&mut rows, "p", &state("a", Phase::Failed), &job);
        assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        assert!(rows[1].job.is_none() && rows[1].rate == 0 && rows[1].ended > 0);
        // Tried again: the same row, on top, without the old error.
        put(&mut rows, "p", &state("a", Phase::Running), &job);
        assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        // The same name at another plugin is another download.
        put(&mut rows, "q", &state("a", Phase::Running), &job);
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn streamable_requires_running_and_confined_file() {
        let (mut rows, job) = (Vec::new(), job());
        let dir = std::env::temp_dir().join(format!("folderfox-download-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("movie.mp4");
        std::fs::write(&file, b"x").unwrap();
        let state = folderfox_plugin::Job {
            id: "s".into(),
            dest: dir.clone(),
            file: Some(file.clone()),
            streamable: true,
            phase: Phase::Running,
            ..Default::default()
        };
        put(&mut rows, "p", &state, &job);
        assert!(rows[0].streamable && rows[0].file.as_ref() == Some(&file));
        put(&mut rows, "p", &folderfox_plugin::Job { phase: Phase::Done, streamable: false, ..state.clone() }, &job);
        assert!(!rows.iter().find(|r| r.id == "s").unwrap().streamable);
        put(&mut rows, "p", &folderfox_plugin::Job { phase: Phase::Running, ..state.clone() }, &job);
        let outside = dir.parent().unwrap().join(format!("folderfox-outside-{}.mp4", std::process::id()));
        std::fs::write(&outside, b"x").unwrap();
        let link = dir.join("evil.mp4");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, &link).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&outside, &link).is_ok();
        #[cfg(not(any(unix, windows)))]
        let linked = false;
        if linked {
            let bad = folderfox_plugin::Job { file: Some(link), ..state.clone() };
            put(&mut rows, "p", &bad, &job);
            let row = rows.iter().find(|r| r.id == "s").unwrap();
            assert!(row.file.is_none() && !row.streamable);
        }
        let _ = std::fs::remove_file(outside);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn network_downloads_keep_file_for_open_and_hash_but_disable_streaming() {
        let (mut rows, job) = (Vec::new(), job());
        #[cfg(windows)]
        let (dest, file) = (PathBuf::from(r"\\server\share\dl"), PathBuf::from(r"\\server\share\dl\video.mp4"));
        #[cfg(not(windows))]
        let (dest, file) = {
            let base = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/run/user/1000"))
                .join("gvfs");
            let d = base.join("smb-share:server=nas,share=dl");
            (d.clone(), d.join("video.mp4"))
        };
        if crate::fs::is_network(&file) {
            let done = folderfox_plugin::Job {
                id: "net-done".into(),
                dest: dest.clone(),
                file: Some(file.clone()),
                phase: Phase::Done,
                ..Default::default()
            };
            put(&mut rows, "p", &done, &job);
            let row = rows.iter().find(|r| r.id == "net-done").unwrap();
            assert_eq!(row.file.as_ref(), Some(&file));
            assert!(!row.streamable);

            let running = folderfox_plugin::Job {
                id: "net-run".into(),
                dest,
                file: Some(file.clone()),
                streamable: true,
                phase: Phase::Running,
                ..Default::default()
            };
            put(&mut rows, "p", &running, &job);
            let row = rows.iter().find(|r| r.id == "net-run").unwrap();
            assert_eq!(row.file.as_ref(), Some(&file));
            assert!(!row.streamable, "streaming must stay disabled on network paths");
        }
    }

    #[test]
    fn a_plugin_can_not_fill_the_list() {
        let (mut rows, job) = (Vec::new(), job());
        for i in 0..MOST + 20 {
            put(&mut rows, "p", &state(&i.to_string(), Phase::Done), &job);
        }
        assert_eq!((rows.len(), rows[0].id.as_str()), (MOST, "519"));
        let wild = folderfox_plugin::Job {
            map: vec![255; 5000],
            file: Some("relative.exe".into()),
            title: "x".repeat(9999),
            link: "y".repeat(99_999),
            ..state("w", Phase::Running)
        };
        put(&mut rows, "p", &wild, &job);
        let row = &rows[0];
        assert_eq!((row.map.len(), row.map[0], row.title.len()), (MAP, 100, 300));
        assert!(row.file.is_none() && row.link.is_empty());
        // Only a file where the download went can be opened from the list.
        let dir = std::env::temp_dir();
        for (file, kept) in [(dir.join("d/a.zip"), true), (dir.join("other"), false), (dir.join("d/../x"), false)] {
            let state = folderfox_plugin::Job { dest: dir.join("d"), file: Some(file), ..state("f", Phase::Done) };
            put(&mut rows, "p", &state, &job);
            assert_eq!(rows.iter().find(|r| r.id == "f").unwrap().file.is_some(), kept);
        }
    }
}
