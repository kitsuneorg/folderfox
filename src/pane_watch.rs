// File-system, Recycle Bin, git-status debounce and folder-size background work for `FilePane`.
//
// Included into `pane.rs` so private fields and helpers stay in the same module.

/// Watcher changes ask for the git status once they pause for this long...
const GIT_DEBOUNCE: Duration = Duration::from_millis(300);
/// ... and at least this often while they keep coming (a long build).
const GIT_DEBOUNCE_MAX: Duration = Duration::from_secs(2);

/// How long to wait for the git status after one more watcher change, when the
/// first change not covered by a status yet came `waited` ago.
fn git_delay(waited: Duration) -> Duration {
    GIT_DEBOUNCE.min(GIT_DEBOUNCE_MAX.saturating_sub(waited))
}

/// More changed names than this in one batch: read the folder again.
const WATCH_PATCH_MAX: usize = 400;

/// What a folder watch event means for the listing.
#[derive(Debug, PartialEq)]
enum Change {
    /// This item of the folder changed, appeared or went away.
    Name(String),
    /// Read the whole folder again.
    Rescan,
}

/// Changes of the watched folder not yet applied.
#[derive(Default)]
struct Pending {
    names: HashSet<String>,
    rescan: bool,
}

impl Pending {
    fn add(&mut self, changes: impl IntoIterator<Item = Change>) {
        for change in changes {
            match change {
                Change::Name(_) if self.rescan => {}
                Change::Name(n) => {
                    self.names.insert(n);
                    if self.names.len() > WATCH_PATCH_MAX {
                        self.rescan = true;
                        self.names = HashSet::new();
                    }
                }
                Change::Rescan => {
                    self.rescan = true;
                    self.names = HashSet::new();
                }
            }
        }
    }

    fn take(&mut self) -> (HashSet<String>, bool) {
        (std::mem::take(&mut self.names), std::mem::take(&mut self.rescan))
    }
}

/// A folder that could not be watched is tried again after this.
const WATCH_RETRY: Duration = Duration::from_secs(10);
/// A network folder is read again this often: shares may not tell.
const WATCH_POLL: Duration = Duration::from_secs(30);
/// How often the Recycle Bin checks for outside changes while shown.
const TRASH_POLL: Duration = Duration::from_secs(6);

/// How long a watcher-changed entry counts as "changing now".
const CHANGING_NOW_TTL: Duration = Duration::from_secs(5);
/// The "changing now" badge tracks at most this many names.
const CHANGING_NOW_MAX: usize = 32;

#[derive(Clone, Debug)]
struct ChangingEntry {
    name: String,
    at: Instant,
}

/// Records a watcher change for the "changing now" badge (one entry per name,
/// newest last, capped).
fn note_changing_now(entries: &mut Vec<ChangingEntry>, name: String, at: Instant) {
    let key = crate::util::name_key(&name);
    entries.retain(|e| crate::util::name_key(&e.name) != key);
    entries.push(ChangingEntry { name, at });
    if entries.len() > CHANGING_NOW_MAX {
        let excess = entries.len() - CHANGING_NOW_MAX;
        entries.drain(..excess);
    }
}

/// Names still considered changing at `now`.
fn active_changing_names_at(entries: &[ChangingEntry], now: Instant) -> Vec<String> {
    entries
        .iter()
        .filter(|e| now.saturating_duration_since(e.at) < CHANGING_NOW_TTL)
        .map(|e| e.name.clone())
        .collect()
}

/// Drops expired "changing now" entries; true when something was removed.
fn prune_changing_now(entries: &mut Vec<ChangingEntry>, now: Instant) -> bool {
    let before = entries.len();
    entries.retain(|e| now.saturating_duration_since(e.at) < CHANGING_NOW_TTL);
    entries.len() != before
}

/// Read-ahead cache of folder listings: small LRU with a short TTL so a
/// folder opened right after resting on it appears immediately while a quiet
/// refresh still reads the disk again.
const READ_AHEAD_MAX: usize = 12;
const READ_AHEAD_TTL: Duration = Duration::from_secs(15);
const READ_AHEAD_DELAY: Duration = Duration::from_millis(100);

struct ReadAheadEntry {
    key: String,
    entries: Arc<Vec<Entry>>,
    stored: Instant,
    used: u64,
}

struct ReadAheadCache {
    entries: Vec<ReadAheadEntry>,
    clock: u64,
}

static READ_AHEAD: std::sync::Mutex<ReadAheadCache> =
    std::sync::Mutex::new(ReadAheadCache { entries: Vec::new(), clock: 0 });

fn read_ahead_key(path: &Path) -> String {
    crate::util::name_key(&path.to_string_lossy())
}

fn read_ahead_get_at(path: &Path, now: Instant) -> Option<Arc<Vec<Entry>>> {
    let key = read_ahead_key(path);
    let mut cache = READ_AHEAD.lock().unwrap_or_else(|e| e.into_inner());
    let pos = cache.entries.iter().position(|e| e.key == key)?;
    if now.saturating_duration_since(cache.entries[pos].stored) >= READ_AHEAD_TTL {
        cache.entries.remove(pos);
        return None;
    }
    let used = cache.clock;
    cache.clock = used.wrapping_add(1);
    let entry = &mut cache.entries[pos];
    entry.used = used;
    Some(entry.entries.clone())
}

fn read_ahead_put_at(path: &Path, entries: Arc<Vec<Entry>>, now: Instant) {
    let key = read_ahead_key(path);
    let mut cache = READ_AHEAD.lock().unwrap_or_else(|e| e.into_inner());
    cache.entries.retain(|e| e.key != key);
    let used = cache.clock;
    cache.clock = used.wrapping_add(1);
    cache.entries.push(ReadAheadEntry { key, entries, stored: now, used });
    while cache.entries.len() > READ_AHEAD_MAX {
        let Some((oldest, _)) = cache.entries.iter().enumerate().min_by_key(|(_, e)| e.used) else { break };
        cache.entries.remove(oldest);
    }
}

fn read_ahead_peek(path: &Path) -> bool {
    read_ahead_get_at(path, Instant::now()).is_some()
}

fn read_ahead_put(path: &Path, entries: Vec<Entry>) {
    read_ahead_put_at(path, Arc::new(entries), Instant::now());
}

fn read_ahead_take(path: &Path) -> Option<Arc<Vec<Entry>>> {
    let key = read_ahead_key(path);
    let now = Instant::now();
    let mut cache = READ_AHEAD.lock().unwrap_or_else(|e| e.into_inner());
    let pos = cache.entries.iter().position(|e| e.key == key)?;
    let entry = cache.entries.remove(pos);
    (now.saturating_duration_since(entry.stored) < READ_AHEAD_TTL).then_some(entry.entries)
}

fn read_ahead_invalidate(path: &Path) {
    let key = read_ahead_key(path);
    READ_AHEAD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries
        .retain(|e| e.key != key);
}

/// Forgets cached listings under `path` (a changed folder or file operation).
fn read_ahead_invalidate_with_children(path: &Path) {
    read_ahead_invalidate(path);
    let mut cache = READ_AHEAD.lock().unwrap_or_else(|e| e.into_inner());
    let prefix = crate::util::name_key(&path.to_string_lossy());
    let slash = format!("{prefix}{}", std::path::MAIN_SEPARATOR);
    cache.entries.retain(|e| !e.key.starts_with(&slash));
}

/// Turns a notify event on `dir` into listing changes. Access events (open,
/// close without writing) change nothing and are dropped.
fn classify(dir: &Path, res: notify::Result<notify::Event>) -> Vec<Change> {
    use notify::EventKind;
    let Ok(ev) = res else { return vec![Change::Rescan] };
    if matches!(ev.kind, EventKind::Access(_)) {
        return Vec::new();
    }
    if ev.need_rescan() || ev.paths.is_empty() {
        return vec![Change::Rescan];
    }
    let mut out = Vec::new();
    for p in &ev.paths {
        if crate::util::path_eq(p, dir) {
            // The folder itself: its attributes changed (nothing to show), or
            // it was removed / moved away (the read reports the error).
            if matches!(ev.kind, EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_))) {
                out.push(Change::Rescan);
            }
        } else if p.parent().is_some_and(|par| crate::util::path_eq(par, dir))
            && let Some(name) = p.file_name()
        {
            match name.to_str() {
                Some(name) => out.push(Change::Name(name.to_string())),
                // A name in an old encoding cannot be found again by its
                // shown text (several may look the same): read it all.
                None => out.push(Change::Rescan),
            }
        } else {
            out.push(Change::Rescan);
        }
    }
    out
}

#[cfg(test)]
fn apply_watch_patch(base: &[Entry], changed: Vec<(String, Option<Entry>)>) -> Vec<Entry> {
    apply_watch_patch_mode(base, changed, false)
}

/// Applies watcher changes to `base`. With `freeze` existing entries keep
/// their position and changed ones are replaced in place; brand-new entries
/// are appended at the end. Without it changed entries collect at the end for
/// the following sort to place them.
fn apply_watch_patch_mode(base: &[Entry], changed: Vec<(String, Option<Entry>)>, freeze: bool) -> Vec<Entry> {
    // Coalesce repeated events for the same normalized name, keeping ONLY the last
    // event so a modify followed by delete removes the row and double edits never duplicate.
    let mut latest: HashMap<String, Option<Entry>> = HashMap::with_capacity(changed.len());
    for (n, e) in changed {
        latest.insert(crate::util::name_key(&n), e);
    }
    let mut out = Vec::with_capacity(base.len() + latest.len());
    for e in base {
        let key = crate::util::name_key(e.key_ref().as_ref());
        if freeze {
            match latest.remove(&key) {
                Some(Some(new_e)) => out.push(new_e),
                Some(None) => {}
                None => out.push(e.clone()),
            }
        } else if !latest.contains_key(&key) {
            out.push(e.clone());
        }
    }
    out.extend(latest.into_values().flatten());
    out
}

impl FilePane {
    /// `refresh_git` for watcher changes: a burst of them runs git once.
    fn refresh_git_later(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let since = self.git_later.as_ref().map_or(now, |(since, _)| *since);
        let delay = git_delay(now.saturating_duration_since(since));
        let dir = self.path.clone();
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                this.git_later = None;
                // Another folder or a search asks for its own status.
                if this.path == dir && this.search.is_none() {
                    this.refresh_git(cx);
                }
            });
        });
        self.git_later = Some((since, timer));
    }

    /// Reads the git status now; one that was put off is not needed any more.
    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        self.git_later = None;
        if self.search.is_some() || fs::is_shell_path(&self.path) || fs::is_network(&self.path) {
            self.git.clear();
            self.git_branch = None;
            return;
        }
        let dir = self.path.clone();
        let expected_dir = dir.clone();
        let status = cx.background_spawn(async move { git_status_and_branch(&dir) });
        self._git_task = Some(cx.spawn(async move |this, cx| {
            let (git, branch) = status.await;
            let _ = this.update(cx, |this, cx| {
                if this.path == expected_dir && this.search.is_none() {
                    let branch_changed = this.git_branch != branch;
                    this.git = git;
                    this.git_branch = branch;
                    if branch_changed {
                        cx.emit(PaneEvent::Changed);
                    }
                    cx.notify();
                }
            });
        }));
    }

    /// Ctrl+Shift+S: shows or hides folder sizes in this pane. Asked for by
    /// hand, they are also counted on network drives.
    pub fn toggle_folder_sizes(&mut self, cx: &mut Context<Self>) {
        let on = !self.sizes_shown();
        self.sizes_manual = Some(on);
        if on {
            self.compute_sizes(cx);
        } else {
            self.drop_sizes(cx);
        }
    }

    fn drop_sizes(&mut self, cx: &mut Context<Self>) {
        self._sizes_job = None;
        self.sizes_busy = false;
        self.listing.dir_sizes.clear();
        cx.notify();
    }

    /// Whether this pane shows folder sizes: the choice made here, else the
    /// setting, which is for local folders only.
    fn sizes_shown(&self) -> bool {
        // Cloud folders would have to be listed whole over the network.
        if !on_disk(&self.path) || fs::is_home(&self.path) {
            return false;
        }
        self.sizes_manual.unwrap_or(self.sizes_auto && self.sizes_local && self.search.is_none())
    }

    /// Follows the setting.
    fn sync_sizes(&mut self, cx: &mut Context<Self>) {
        let auto = cx.try_global::<crate::settings::General>().is_none_or(|g| g.folder_sizes);
        if self.sizes_auto == auto {
            return;
        }
        self.sizes_auto = auto;
        self.sizes_manual = None;
        if self.sizes_shown() {
            self.compute_sizes(cx);
        } else {
            self.drop_sizes(cx);
        }
    }

    fn listed_dirs(&self) -> Vec<(String, PathBuf)> {
        self.listing.entries.iter().filter(|e| e.is_dir && !e.link).map(|e| (e.key(), self.entry_path(e))).collect()
    }

    /// Shows the stored sizes at once and counts the missing or old ones in
    /// the background, one folder after another.
    fn compute_sizes(&mut self, cx: &mut Context<Self>) {
        self._sizes_job = None;
        self.sizes_busy = false;
        if !self.sizes_shown() {
            return;
        }
        let dirs = self.listed_dirs();
        if dirs.is_empty() {
            return;
        }
        let expected_dir = self.path.clone();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<(String, u64)>();
        let flag = stop.clone();
        std::thread::spawn(move || {
            let mut rest = Vec::new();
            for (key, path) in dirs {
                let known = crate::folder_sizes::known(&path);
                if let Some((size, _)) = known
                    && tx.unbounded_send((key.clone(), size)).is_err()
                {
                    return;
                }
                if !known.is_some_and(|(_, fresh)| fresh) {
                    rest.push((key, path));
                }
            }
            for (key, path) in rest {
                if flag.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                if let Some(size) = crate::folder_sizes::measure(&path, &flag)
                    && tx.unbounded_send((key, size)).is_err()
                {
                    return;
                }
            }
        });
        self.sizes_busy = true;
        let task = cx.spawn(async move |this, cx| {
            let mut first_batch = true;
            while let Some(first) = rx.next().await {
                // Stored sizes are all there in a moment; counted ones come slowly.
                let pause = if std::mem::take(&mut first_batch) { 30 } else { 200 };
                cx.background_executor().timer(Duration::from_millis(pause)).await;
                let mut batch = vec![first];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                if this.update(cx, |this, cx| this.take_sizes(&expected_dir, batch, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.sizes_busy = false;
                cx.notify();
            });
        });
        self._sizes_job = Some((StopOnDrop(stop), task));
    }

    fn take_sizes(&mut self, dir: &Path, sizes: Vec<(String, u64)>, cx: &mut Context<Self>) {
        if self.path != dir || !self.sizes_shown() {
            return;
        }
        let known = &mut self.listing.dir_sizes;
        let mut changed = false;
        for (key, size) in sizes {
            changed |= known.insert(key, size) != Some(size);
        }
        if !changed {
            return;
        }
        // Only the size column depends on them.
        if self.listing.sort_col == COL_SIZE || self.listing.sort_secondary.is_some_and(|(c, _)| c == COL_SIZE) {
            let keep = self.cursor_entry().map(|e| e.key());
            self.after_rebuild(keep, None, false, false, false, cx);
        } else {
            cx.notify();
        }
    }

    /// Stored sizes changed (files grew, an operation ended): shows them.
    pub fn look_at_sizes(&mut self, cx: &mut Context<Self>) {
        if self.sizes_busy || self.loading || !self.sizes_shown() {
            return;
        }
        let (dir, dirs) = (self.path.clone(), self.listed_dirs());
        cx.spawn(async move |this, cx| {
            let sizes = cx
                .background_spawn(async move {
                    dirs.into_iter()
                        .filter_map(|(k, p)| crate::folder_sizes::known(&p).map(|(s, _)| (k, s)))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| this.take_sizes(&dir, sizes, cx));
        })
        .detach();
    }

    /// Watches the current folder. The folder is read once; changes then
    /// patch the listing item by item (one stat per changed name), and only
    /// an overflow or a change of the folder itself reads it again. Access
    /// events (inotify IN_OPEN: our own list_dir, previews, thumbnails) are
    /// ignored: they used to trigger a reload that opened the folder again.
    fn watch(&mut self, cx: &mut Context<Self>) {
        if crate::trash::is_trash(&self.path) {
            // The Recycle Bin has no usable watcher; `watch_trash` polls a
            // lightweight signature instead.
            self._watcher = None;
            self._watch_task = None;
            self.watched = None;
            self.polled = None;
            self._poll_task = None;
            return;
        }
        if self.watched.as_ref() == Some(&self.path) {
            return;
        }
        self._watcher = None;
        self._watch_task = None;
        // Taken while it is set up, given back when that fails: a reload or
        // the timer below tries again.
        self.watched = Some(self.path.clone());

        let dir = self.path.clone();
        if self.polled.as_ref() != Some(&dir) {
            self.polled = Some(dir.clone());
            self._poll_task = Some(cx.spawn({
                let dir = dir.clone();
                async move |this, cx| {
                    let is_net = cx.background_spawn({
                        let dir = dir.clone();
                        async move { fs::is_network(&dir) }
                    });
                    if !is_net.await {
                        return;
                    }
                    loop {
                        cx.background_executor().timer(WATCH_POLL).await;
                        let go_on = this.update(cx, |this, cx| {
                            if !crate::util::path_eq(&this.path, &dir) || this.search.is_some() {
                                return false;
                            }
                            // A read in flight brings everything anyway.
                            if !this.loading {
                                this.reload(cx);
                            }
                            true
                        });
                        if !go_on.unwrap_or(false) {
                            break;
                        }
                    }
                }
            }));
        }
        // Changes are gathered here, not queued: a burst of them costs at
        // most WATCH_PATCH_MAX names, then one "read it all again".
        let pending: Arc<std::sync::Mutex<Pending>> = Arc::default();
        let (wake_tx, mut wake_rx) = futures::channel::mpsc::channel::<()>(1);
        // Off the window's thread: subscribing on a slow network share waits.
        let setup = cx.background_spawn({
            let (dir, pending) = (dir.clone(), pending.clone());
            async move {
                let mut wake = wake_tx;
                let mut watcher = notify::recommended_watcher({
                    let dir = dir.clone();
                    move |res: notify::Result<notify::Event>| {
                        pending.lock().unwrap_or_else(|e| e.into_inner()).add(classify(&dir, res));
                        let _ = wake.try_send(());
                    }
                })
                .ok()?;
                use notify::Watcher as _;
                watcher.watch(&dir, notify::RecursiveMode::NonRecursive).ok()?;
                Some(watcher)
            }
        });
        self._watch_task = Some(cx.spawn(async move |this, cx| {
            let Some(watcher) = setup.await else {
                let _ = this.update(cx, |this, cx| {
                    if this.watched.as_ref() != Some(&dir) {
                        return;
                    }
                    this.watched = None;
                    this.watch_failed = true;
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(WATCH_RETRY).await;
                        let _ = this.update(cx, |this, cx| {
                            if this.watched.is_none() && this.search.is_none() && crate::util::path_eq(&this.path, &dir) {
                                this.watch(cx);
                            }
                        });
                    })
                    .detach();
                });
                return;
            };
            let watching = this.update(cx, |this, cx| {
                this._watcher = Some(watcher);
                // Watched again after a failure: what changed meanwhile.
                if std::mem::take(&mut this.watch_failed) && !this.loading {
                    this.reload(cx);
                }
            });
            if watching.is_err() {
                return;
            }
            loop {
                if wake_rx.next().await.is_none() {
                    break;
                }
                // Gather what comes within 150 ms into one update.
                cx.background_executor().timer(Duration::from_millis(150)).await;
                let (names, rescan) = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
                if rescan {
                    if this.update(cx, |this, cx| this.reload(cx)).is_err() {
                        break;
                    }
                    continue;
                }
                if names.is_empty() {
                    continue;
                }
                let base = dir.clone();
                let read: Vec<(String, Option<Entry>)> = cx
                    .background_spawn(async move {
                        names.into_iter().map(|n| { let e = fs::entry_of(&base.join(&n)); (n, e) }).collect()
                    })
                    .await;
                if this.update(cx, |this, cx| this.patch_listing(&dir, read, cx)).is_err() {
                    break;
                }
            }
        }));
    }

    /// Watches the Recycle Bin while it is shown: a cheap background signature
    /// every few seconds, reloading only when items changed outside FolderFox.
    fn watch_trash(&mut self, cx: &mut Context<Self>) {
        if !crate::trash::is_trash(&self.path) || self.search.is_some() {
            self._trash_task = None;
            self.trash_sig = None;
            return;
        }
        if self._trash_task.is_some() {
            return;
        }
        self._trash_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TRASH_POLL).await;
                let should_poll = this
                    .read_with(cx, |this, _| {
                        crate::trash::is_trash(&this.path) && this.search.is_none() && !this.loading
                    })
                    .unwrap_or(false);
                if !should_poll {
                    let alive = this
                        .read_with(cx, |this, _| crate::trash::is_trash(&this.path) && this.search.is_none())
                        .unwrap_or(false);
                    if !alive {
                        return;
                    }
                    continue;
                }
                let sig = cx.background_spawn(async move { crate::trash::signature() }).await;
                let Some(sig) = sig else { continue };
                let keep_going = this.update(cx, |this, cx| {
                    if !crate::trash::is_trash(&this.path) || this.search.is_some() {
                        return false;
                    }
                    match this.trash_sig {
                        None => this.trash_sig = Some(sig),
                        Some(old) if old != sig => {
                            this.trash_sig = Some(sig);
                            this.reload(cx);
                        }
                        Some(_) => {}
                    }
                    true
                });
                if !keep_going.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    /// Replaces the changed items of the listing (removed ones are `None`).
    fn patch_listing(&mut self, dir: &Path, changed: Vec<(String, Option<Entry>)>, cx: &mut Context<Self>) {
        // A search shows other folders; a load in flight brings everything anyway.
        if !crate::util::path_eq(&self.path, dir) || self.search.is_some() || changed.is_empty() {
            return;
        }
        if self.loading {
            self.dirty_watch = true;
            return;
        }
        // Watcher changes invalidate pre-read listings and mark the changed
        // files as "changing now".
        read_ahead_invalidate(dir);
        for (name, _) in &changed {
            read_ahead_invalidate(&dir.join(name));
        }
        let changed_names: Vec<String> =
            changed.iter().filter(|(_, e)| e.is_some()).map(|(n, _)| n.clone()).collect();
        self.record_changing_now(changed_names, cx);
        if self.patch_busy {
            if self.pending_watch_patch.len().saturating_add(changed.len()) > WATCH_PATCH_MAX {
                // Burst overflowed the bounded queue: drop pending incremental work and rescan.
                self.patch_gen = self.patch_gen.wrapping_add(1);
                self._patch_task = None;
                self.patch_busy = false;
                self.pending_watch_patch.clear();
                self.reload(cx);
                return;
            }
            self.pending_watch_patch.extend(changed);
            return;
        }
        let keep = self.cursor_entry().map(|e| e.key());
        let last_row = self.cursor;
        crate::preview::forget_stats(dir);
        self.refresh_git_later(cx);

        // For large folders, clone/patch entries off the UI thread on a dedicated
        // `_patch_task` (separate from `_rebuild_task` so filter/sort changes never
        // cancel an in-flight watcher patch or strand `patch_busy = true`).
        if self.listing.entries.len() >= ASYNC_REBUILD_MIN {
            self.patch_busy = true;
            self.patch_gen = self.patch_gen.wrapping_add(1);
            let pgen = self.patch_gen;
            let base_entries = self.listing.entries.clone();
            let dir_owned = dir.to_path_buf();
            let frozen = self.freeze_order;
            self._patch_task = Some(cx.spawn(async move |this, cx| {
                let new_entries = cx
                    .background_spawn(async move { Arc::new(apply_watch_patch_mode(&base_entries, changed, frozen)) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.patch_gen != pgen || !crate::util::path_eq(&this.path, &dir_owned) || this.search.is_some() {
                        return;
                    }
                    this.patch_busy = false;
                    this.listing.entries = new_entries;
                    // Rebuild with whatever filter / sort / spec is active RIGHT NOW.
                    let cur_keep = this.cursor_entry().map(|e| e.key()).or(keep);
                    let cur_row = this.cursor.or(last_row);
                    this.after_rebuild(cur_keep, cur_row, false, false, false, cx);
                    if !this.sizes_busy
                        && this.listing.entries.iter().any(|e| e.is_dir && !e.link && !this.listing.dir_sizes.contains_key(&e.key()))
                    {
                        this.compute_sizes(cx);
                    }
                    cx.emit(PaneEvent::Listed);
                    if !this.pending_watch_patch.is_empty() {
                        let queued = std::mem::take(&mut this.pending_watch_patch);
                        this.patch_listing(&dir_owned, queued, cx);
                    }
                });
            }));
            return;
        }

        // Small folder: drop `view`'s shared Arc before mutating so `Arc::make_mut`
        // updates in place without cloning, keeping only the last event per name.
        // Not when the patch may grow the folder to `ASYNC_REBUILD_MIN`: that
        // rebuild runs in the background and the rows on screen need their
        // `view` until it is done.
        let stays_small = self.listing.entries.len().saturating_add(changed.len()) < ASYNC_REBUILD_MIN;
        if stays_small && Arc::ptr_eq(&self.listing.entries, &self.listing.view) {
            self.listing.view = Arc::new(Vec::new());
        }
        let mut latest: HashMap<String, Option<Entry>> = HashMap::with_capacity(changed.len());
        for (n, e) in changed {
            latest.insert(crate::util::name_key(&n), e);
        }
        let frozen = self.freeze_order;
        let entries = Arc::make_mut(&mut self.listing.entries);
        if frozen {
            // Keep existing entries in place; changed ones are replaced where
            // they stand and brand-new ones go to the end.
            let mut out = Vec::with_capacity(entries.len() + latest.len());
            for e in entries.iter() {
                let key = crate::util::name_key(e.key_ref().as_ref());
                match latest.remove(&key) {
                    Some(Some(new_e)) => out.push(new_e),
                    Some(None) => {}
                    None => out.push(e.clone()),
                }
            }
            out.extend(latest.into_values().flatten());
            *entries = out;
        } else {
            entries.retain(|e| !latest.contains_key(&crate::util::name_key(e.key_ref().as_ref())));
            entries.extend(latest.into_values().flatten());
        }
        self.after_rebuild(keep, last_row, false, false, false, cx);
        if !self.sizes_busy && self.listing.entries.iter().any(|e| e.is_dir && !e.link && !self.listing.dir_sizes.contains_key(&e.key())) {
            self.compute_sizes(cx);
        }
        cx.emit(PaneEvent::Listed);
    }
}
