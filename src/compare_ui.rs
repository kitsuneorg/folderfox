//! Quick Compare modal (`FEN-031.2`): compares two folders using
//! `folderfox_core::compare::compare_sets`, clearly separating metadata-only
//! matches (`UnverifiedSameSizeMtime`) from SHA-256 `VerifiedEqual`.

use crate::design::{empty_state, inline_error_banner, modal_footer, modal_header};
use crate::ui::{ButtonA11y as _, CenteredDialog as _, ResizableSpec};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use folderfox_core::compare::{CompareRow, CompareStatus, FileFingerprint, compare_sets};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};

#[derive(Default)]
struct ScanOutcome {
    files: Vec<FileFingerprint>,
    dir_err: Option<String>,
    skipped: usize,
}

#[derive(Default)]
struct CompareOutcome {
    rows: Vec<CompareRow>,
    left_err: Option<String>,
    right_err: Option<String>,
    skipped: usize,
    hash_errors: usize,
}

/// A background scan or hash run: progress counters, cancel flag, result.
#[derive(Default)]
struct Work {
    cancel: AtomicBool,
    total: AtomicU64,
    done: AtomicU64,
    result: Mutex<Option<CompareOutcome>>,
}

const MAX_RECURSIVE_DEPTH: usize = 32;
const MAX_RECURSIVE_FILES: usize = 100_000;

pub struct QuickCompareModal {
    left_dir: PathBuf,
    right_dir: PathBuf,
    rows: Vec<CompareRow>,
    visible_indices: Vec<usize>,
    only_diffs: bool,
    recursive: bool,
    left_err: Option<String>,
    right_err: Option<String>,
    skipped_items: usize,
    hash_errors: usize,
    verified: bool,
    scroll: UniformListScrollHandle,
    /// The running scan/hash (None = idle) and whether it hashes (else scans).
    work: Option<Arc<Work>>,
    hashing: bool,
    /// A one-way copy started from the table is running.
    copying: bool,
    copy_error: Option<String>,
    _task: Option<Task<()>>,
}

impl Drop for QuickCompareModal {
    /// Closing the dialog stops the background work.
    fn drop(&mut self) {
        if let Some(w) = &self.work {
            w.cancel.store(true, Ordering::Relaxed);
        }
    }
}

pub fn open(left_dir: PathBuf, right_dir: PathBuf, window: &mut Window, cx: &mut App) {
    let subtitle: SharedString = trf(
        "Слева: {}  |  Справа: {}",
        &[&left_dir.display(), &right_dir.display()],
    )
    .into();
    let view = cx.new(|cx| QuickCompareModal::new(left_dir, right_dir, cx));
    window.open_resizable_centered(cx, ResizableSpec::design(720., 600., 480., 320.), move |dialog, _, cx| {
        dialog
            .title(modal_header(
                Lucide::GitCompare,
                tr("Быстрое сравнение папок"),
                Some(subtitle.clone()),
                cx,
            ))
            .child(view.clone())
            .footer(
                modal_footer(cx).child(div().flex_1()).child(
                    Button::new("qc-close")
                        .small()
                        .label(tr("Закрыть"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileMetaStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileMetaStamp {
    fn of(m: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Self {
            len: m.len(),
            modified: m.modified().ok(),
            #[cfg(unix)]
            dev: m.dev(),
            #[cfg(unix)]
            ino: m.ino(),
        }
    }
}

/// Lossless key for matching files without collapsing distinct non-UTF-8 Unix names.
fn exact_name_key(os: &std::ffi::OsStr) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        if let Ok(s) = std::str::from_utf8(os.as_bytes()) {
            return s.to_string();
        }
        let mut hex = String::with_capacity(os.as_bytes().len() * 2 + 2);
        hex.push_str("\0x");
        for b in os.as_bytes() {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
        hex
    }
    #[cfg(not(unix))]
    {
        crate::util::name_key(&os.to_string_lossy())
    }
}

fn scan_dir(
    dir: &Path,
    hashes: Option<&HashMap<String, ([u8; 32], FileMetaStamp)>>,
    recursive: bool,
    cancel: &AtomicBool,
) -> ScanOutcome {
    let mut out = ScanOutcome::default();
    if let Err(e) = walk_dir(dir, "", "", 0, recursive, hashes, cancel, &mut out) {
        out.files.clear();
        out.dir_err = Some(e.to_string());
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn walk_dir(
    dir: &Path,
    rel_prefix: &str,
    key_prefix: &str,
    depth: usize,
    recursive: bool,
    hashes: Option<&HashMap<String, ([u8; 32], FileMetaStamp)>>,
    cancel: &AtomicBool,
    out: &mut ScanOutcome,
) -> std::io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    let rd = std::fs::read_dir(dir)?;
    for entry in rd {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        if out.files.len() >= MAX_RECURSIVE_FILES {
            return Ok(());
        }
        let Ok(entry) = entry else {
            out.skipped += 1;
            continue;
        };
        // `file_type()` does not follow symlinks, so directory symlinks and
        // reparse points are never traversed.
        let Ok(ft) = entry.file_type() else {
            out.skipped += 1;
            continue;
        };
        let raw_name = entry.file_name();
        let name = raw_name.to_string_lossy().into_owned();
        let key_part = exact_name_key(&raw_name);
        if ft.is_dir() {
            if !recursive {
                continue;
            }
            if depth >= MAX_RECURSIVE_DEPTH {
                out.skipped += 1;
                continue;
            }
            let next_rel = if rel_prefix.is_empty() { name } else { format!("{rel_prefix}/{name}") };
            let next_key = if key_prefix.is_empty() { key_part } else { format!("{key_prefix}/{key_part}") };
            if walk_dir(&entry.path(), &next_rel, &next_key, depth + 1, recursive, hashes, cancel, out).is_err() {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                out.skipped += 1;
            }
            continue;
        }
        if !ft.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            out.skipped += 1;
            continue;
        };
        let rel_path = if rel_prefix.is_empty() { name } else { format!("{rel_prefix}/{name}") };
        let hash_key = if key_prefix.is_empty() { key_part } else { format!("{key_prefix}/{key_part}") };
        let mtime_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        let cur_stamp = FileMetaStamp::of(&meta);
        // Only attach a previously computed hash if the file's identity and
        // metadata still match what was hashed.
        let content_hash = hashes
            .and_then(|m| m.get(&hash_key))
            .filter(|(_, stamped)| *stamped == cur_stamp)
            .map(|(h, _)| *h);
        out.files.push(FileFingerprint {
            rel_path,
            size: meta.len(),
            mtime_secs,
            content_hash,
        });
    }
    Ok(())
}

/// Builds a filesystem path from a forward-slash relative path, component by
/// component, so nested paths work the same on every platform.
fn join_rel(dir: &Path, rel_path: &str) -> PathBuf {
    let mut out = dir.to_path_buf();
    for part in rel_path.split('/') {
        out.push(part);
    }
    out
}

/// The destination folder for a copy of `rel_path` into `dir` (its parent below `dir`).
#[cfg(test)]
fn copy_dest_dir(dir: &Path, rel_path: &str) -> PathBuf {
    let full = join_rel(dir, rel_path);
    full.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dir.to_path_buf())
}

/// Hash-map key for a forward-slash relative path; matches the per-component
/// key built during `walk_dir` (including non-UTF-8 Unix names).
fn rel_hash_key(rel_path: &str) -> String {
    let mut key = String::with_capacity(rel_path.len());
    for (i, part) in rel_path.split('/').enumerate() {
        if i > 0 {
            key.push('/');
        }
        key.push_str(&exact_name_key(std::ffi::OsStr::new(part)));
    }
    key
}

/// SHA-256 of a file with before/after metadata verification; `None` if the
/// file changed during hashing, errored, or was cancelled.
fn sha256_file_stamped(path: &Path, cancel: &AtomicBool, done: &AtomicU64) -> Option<([u8; 32], FileMetaStamp)> {
    use sha2::{Digest as _, Sha256};
    use std::io::Read as _;
    let before = FileMetaStamp::of(&std::fs::metadata(path).ok()?);
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        done.fetch_add(n as u64, Ordering::Relaxed);
    }
    drop(f);
    let after = FileMetaStamp::of(&std::fs::metadata(path).ok()?);
    if before != after {
        return None;
    }
    Some((h.finalize().into(), after))
}

/// Scans both folders and compares them by metadata.
fn compare_dirs(left: &Path, right: &Path, recursive: bool, cancel: &AtomicBool) -> CompareOutcome {
    let l = scan_dir(left, None, recursive, cancel);
    let r = scan_dir(right, None, recursive, cancel);
    let rows = compare_sets(&l.files, &r.files, cfg!(windows));
    CompareOutcome {
        rows,
        left_err: l.dir_err,
        right_err: r.dir_err,
        skipped: l.skipped + r.skipped,
        hash_errors: 0,
    }
}

/// Hashes the `names` present in both folders (progress by bytes) and compares again.
fn compare_hashed(left: &Path, right: &Path, names: &[String], recursive: bool, w: &Work) -> CompareOutcome {
    let size = |dir: &Path, n: &String| std::fs::metadata(join_rel(dir, n)).map_or(0, |m| m.len());
    let total: u64 = names.iter().map(|n| size(left, n) + size(right, n)).sum();
    w.total.store(total, Ordering::Relaxed);
    let (mut lh, mut rh) = (HashMap::new(), HashMap::new());
    let mut hash_errors = 0usize;
    for n in names {
        let lp = join_rel(left, n);
        let rp = join_rel(right, n);
        let key = rel_hash_key(n);
        match sha256_file_stamped(&lp, &w.cancel, &w.done) {
            Some(pair) => {
                lh.insert(key.clone(), pair);
            }
            None if !w.cancel.load(Ordering::Relaxed) => hash_errors += 1,
            None => return CompareOutcome::default(),
        }
        match sha256_file_stamped(&rp, &w.cancel, &w.done) {
            Some(pair) => {
                rh.insert(key, pair);
            }
            None if !w.cancel.load(Ordering::Relaxed) => hash_errors += 1,
            None => return CompareOutcome::default(),
        }
        if w.cancel.load(Ordering::Relaxed) {
            return CompareOutcome::default();
        }
    }
    let l = scan_dir(left, Some(&lh), recursive, &w.cancel);
    let r = scan_dir(right, Some(&rh), recursive, &w.cancel);
    let rows = compare_sets(&l.files, &r.files, cfg!(windows));
    CompareOutcome {
        rows,
        left_err: l.dir_err,
        right_err: r.dir_err,
        skipped: l.skipped + r.skipped,
        hash_errors,
    }
}

fn is_diff_status(st: CompareStatus) -> bool {
    !matches!(st, CompareStatus::VerifiedEqual | CompareStatus::UnverifiedSameSizeMtime)
}

/// Which one-way copy buttons a compared row offers: `(left_to_right, right_to_left)`.
fn copy_directions(st: CompareStatus) -> (bool, bool) {
    match st {
        CompareStatus::OnlyLeft => (true, false),
        CompareStatus::OnlyRight => (false, true),
        CompareStatus::VerifiedEqual | CompareStatus::UnverifiedSameSizeMtime => (false, false),
        CompareStatus::DifferentSize | CompareStatus::SameSizeDiffMtime | CompareStatus::VerifiedDifferent => (true, true),
    }
}

fn filter_row_indices(rows: &[CompareRow], only_diffs: bool) -> Vec<usize> {
    if !only_diffs {
        return (0..rows.len()).collect();
    }
    rows.iter()
        .enumerate()
        .filter_map(|(i, r)| is_diff_status(r.status).then_some(i))
        .collect()
}

fn status_badge(st: CompareStatus, muted: Hsla, success: Hsla, danger: Hsla, warning: Hsla) -> (&'static str, Hsla) {
    match st {
        CompareStatus::OnlyLeft => (tr("Только слева"), warning),
        CompareStatus::OnlyRight => (tr("Только справа"), warning),
        CompareStatus::DifferentSize | CompareStatus::SameSizeDiffMtime | CompareStatus::VerifiedDifferent => {
            (tr("Различаются"), danger)
        }
        CompareStatus::UnverifiedSameSizeMtime => (tr("Совпадает (метаданные)"), muted),
        CompareStatus::VerifiedEqual => (tr("Проверено SHA-256"), success),
    }
}

impl QuickCompareModal {
    fn new(left_dir: PathBuf, right_dir: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut m = Self {
            left_dir,
            right_dir,
            rows: Vec::new(),
            visible_indices: Vec::new(),
            only_diffs: false,
            recursive: false,
            left_err: None,
            right_err: None,
            skipped_items: 0,
            hash_errors: 0,
            verified: false,
            scroll: UniformListScrollHandle::new(),
            work: None,
            hashing: false,
            copying: false,
            copy_error: None,
            _task: None,
        };
        if crate::util::path_eq(&m.left_dir, &m.right_dir) {
            m.right_err = Some(tr("Откройте две разные папки в двухпанельном режиме для сравнения").into());
            return m;
        }
        m.rescan(cx);
        m
    }

    fn rebuild_visible(&mut self) {
        self.visible_indices = filter_row_indices(&self.rows, self.only_diffs);
    }

    fn rescan(&mut self, cx: &mut Context<Self>) {
        if self.work.is_some() {
            return;
        }
        let (l, r) = (self.left_dir.clone(), self.right_dir.clone());
        let recursive = self.recursive;
        self.verified = false;
        self.copy_error = None;
        self.start(false, move |w| compare_dirs(&l, &r, recursive, &w.cancel), cx);
        cx.notify();
    }

    /// Copies one side's entry over the other side through the ops worker,
    /// keeping all symlink/reparse checks and directory creation inside the
    /// worker itself to prevent queue-wait TOCTOU.
    fn copy_entry(&mut self, rel_path: String, left_to_right: bool, window: &Window, cx: &mut Context<Self>) {
        if self.work.is_some() || self.copying {
            return;
        }
        let win_id = window.window_handle().window_id().as_u64();
        let (src_root, dest_root) = if left_to_right {
            (self.left_dir.clone(), self.right_dir.clone())
        } else {
            (self.right_dir.clone(), self.left_dir.clone())
        };
        self.copying = true;
        self.copy_error = None;
        cx.notify();
        let rx = crate::ops::copy_relative_for_window(win_id, src_root, dest_root, rel_path);
        cx.spawn(async move |this, cx| {
            let outcome = rx.await.unwrap_or_else(|_| Err(tr("Копирование прервано").to_string()));
            let _ = this.update(cx, |this, cx| {
                this.copying = false;
                match outcome {
                    Ok(()) => {
                        this.copy_error = None;
                        this.rescan(cx);
                    }
                    Err(e) => {
                        this.copy_error = Some(e);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn toggle_recursive(&mut self, cx: &mut Context<Self>) {
        if self.copying {
            return;
        }
        self.recursive = !self.recursive;
        self.cancel_work(cx);
        self.rescan(cx);
    }

    fn toggle_only_diffs(&mut self, cx: &mut Context<Self>) {
        self.only_diffs = !self.only_diffs;
        self.rebuild_visible();
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// Runs `job` on its own thread; a timer task shows progress and picks up the result.
    fn start(&mut self, hashing: bool, job: impl FnOnce(&Work) -> CompareOutcome + Send + 'static, cx: &mut Context<Self>) {
        let work = Arc::new(Work::default());
        self.work = Some(work.clone());
        self.hashing = hashing;
        let w = work.clone();
        std::thread::spawn(move || {
            let outcome = job(&w);
            *w.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
        });
        self._task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
                let finished = this.update(cx, |this, cx| {
                    let is_current = this.work.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &work));
                    if !is_current {
                        return true;
                    }
                    let outcome = work.result.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(outcome) = outcome {
                        if !work.cancel.load(Ordering::Relaxed) {
                            this.rows = outcome.rows;
                            this.left_err = outcome.left_err;
                            this.right_err = outcome.right_err;
                            this.skipped_items = outcome.skipped;
                            this.hash_errors = outcome.hash_errors;
                            this.verified |= this.hashing;
                            this.rebuild_visible();
                        }
                        this.work = None;
                    }
                    cx.notify();
                    this.work.is_none()
                });
                if finished.unwrap_or(true) {
                    break;
                }
            }
        }));
    }

    fn verify_hashes(&mut self, cx: &mut Context<Self>) {
        if self.work.is_some() || self.copying {
            return;
        }
        let names: Vec<String> = self
            .rows
            .iter()
            .filter(|r| matches!(r.status, CompareStatus::UnverifiedSameSizeMtime | CompareStatus::SameSizeDiffMtime))
            .map(|r| r.rel_path.clone())
            .collect();
        let (l, r) = (self.left_dir.clone(), self.right_dir.clone());
        let recursive = self.recursive;
        self.start(true, move |w| compare_hashed(&l, &r, &names, recursive, w), cx);
        cx.notify();
    }

    fn cancel_work(&mut self, cx: &mut Context<Self>) {
        if let Some(w) = self.work.take() {
            w.cancel.store(true, Ordering::Relaxed);
        }
        self._task = None;
        cx.notify();
    }

    fn render_rows(&mut self, range: std::ops::Range<usize>, _window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let (fg, muted, success, danger, warning) =
            (theme.foreground, theme.muted_foreground, theme.success, theme.danger, theme.warning);
        let busy = self.work.is_some() || self.copying;
        let mut out = Vec::with_capacity(range.len());
        for vis_i in range {
            let Some(&row_i) = self.visible_indices.get(vis_i) else {
                continue;
            };
            let Some(row) = self.rows.get(row_i).cloned() else {
                continue;
            };
            let (label, color) = status_badge(row.status, muted, success, danger, warning);
            let (ltr_dir, rtl_dir) = copy_directions(row.status);
            let ltr = ltr_dir && row.left_size.is_some();
            let rtl = rtl_dir && row.right_size.is_some();

            let left_cell = if let Some(size) = row.left_size {
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .items_center()
                    .child(div().min_w_0().truncate().text_color(fg).child(row.rel_path.clone()))
                    .child(div().flex_shrink_0().text_color(muted).child(crate::fs::format_size(size)))
            } else {
                h_flex().flex_1().min_w_0().text_color(muted).child("—")
            };
            let right_cell = if let Some(size) = row.right_size {
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .items_center()
                    .child(div().min_w_0().truncate().text_color(fg).child(row.rel_path.clone()))
                    .child(div().flex_shrink_0().text_color(muted).child(crate::fs::format_size(size)))
            } else {
                h_flex().flex_1().min_w_0().text_color(muted).child("—")
            };

            let rel_lr = row.rel_path.clone();
            let rel_rl = row.rel_path.clone();
            let mut center = h_flex()
                .w(crate::ui::s(210.))
                .flex_shrink_0()
                .gap_1()
                .items_center()
                .justify_center();
            if ltr {
                center = center.child(
                    Button::new(("qc-copy-lr", vis_i))
                        .xsmall()
                        .ghost()
                        .disabled(busy)
                        .label("→")
                        .named_tooltip(tr("Копировать слева направо"))
                        .on_click(cx.listener(move |this, _, window, cx| this.copy_entry(rel_lr.clone(), true, window, cx))),
                );
            }
            center = center.child(div().flex_1().min_w_0().truncate().text_center().text_color(color).child(label));
            if rtl {
                center = center.child(
                    Button::new(("qc-copy-rl", vis_i))
                        .xsmall()
                        .ghost()
                        .disabled(busy)
                        .label("←")
                        .named_tooltip(tr("Копировать справа налево"))
                        .on_click(cx.listener(move |this, _, window, cx| this.copy_entry(rel_rl.clone(), false, window, cx))),
                );
            }

            out.push(
                h_flex()
                    .h(crate::ui::s(24.))
                    .w_full()
                    .min_w_0()
                    .px_1()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .child(left_cell)
                    .child(center)
                    .child(right_cell)
                    .into_any_element(),
            );
        }
        out
    }
}

impl Render for QuickCompareModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, primary) = (theme.muted_foreground, theme.border, theme.primary);

        let busy = self.work.clone();
        let progress = busy.as_ref().map(|w| (w.done.load(Ordering::Relaxed), w.total.load(Ordering::Relaxed)));

        let mut warnings = Vec::new();
        if let Some(e) = &self.left_err {
            warnings.push(trf("Ошибка чтения левой папки: {}", &[&crate::i18n::say(e)]));
        }
        if let Some(e) = &self.right_err {
            warnings.push(trf("Ошибка чтения правой папки: {}", &[&crate::i18n::say(e)]));
        }
        if self.skipped_items > 0 {
            warnings.push(trf("Пропущено элементов с ошибками чтения: {}", &[&self.skipped_items]));
        }
        if self.hash_errors > 0 {
            warnings.push(trf("Не удалось прочитать при проверке SHA-256: {}", &[&self.hash_errors]));
        }
        if let Some(e) = &self.copy_error {
            warnings.push(trf("Ошибка копирования: {}", &[&crate::i18n::say(e)]));
        }
        let has_errors = !warnings.is_empty();
        let error_banners: Vec<AnyElement> = warnings
            .into_iter()
            .map(|msg| inline_error_banner(msg, cx).into_any_element())
            .collect();

        let visible_count = self.visible_indices.len();
        let total_count = self.rows.len();
        let left_name = self
            .left_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.left_dir.display().to_string());
        let right_name = self
            .right_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.right_dir.display().to_string());
        let table_header = h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .px_1()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(muted)
            .child(div().flex_1().min_w_0().truncate().child(trf("Слева: {}", &[&left_name])))
            .child(div().w(crate::ui::s(210.)).flex_shrink_0().text_center().child(tr("Статус и действия")))
            .child(div().flex_1().min_w_0().truncate().text_right().child(trf("Справа: {}", &[&right_name])));

        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .p_2()
            .when(has_errors, |d| {
                d.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_start()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .children(error_banners),
                        )
                        .child(
                            Button::new("qc-retry")
                                .small()
                                .disabled(busy.is_some() || self.copying)
                                .label(tr("Повторить сканирование"))
                                .on_click(cx.listener(|this, _, _, cx| this.rescan(cx))),
                        ),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("qc-verify")
                            .primary()
                            .small()
                            .disabled(busy.is_some() || self.copying)
                            .label(tr("Проверить содержимое (SHA-256)"))
                            .on_click(cx.listener(|this, _, _, cx| this.verify_hashes(cx))),
                    )
                    .child(
                        Button::new("qc-only-diffs")
                            .small()
                            .selected(self.only_diffs)
                            .label(tr("Только различия"))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_only_diffs(cx))),
                    )
                    .child(
                        Button::new("qc-recursive")
                            .small()
                            .disabled(self.copying)
                            .selected(self.recursive)
                            .label(tr("Подпапки"))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_recursive(cx))),
                    )
                    .when(busy.is_some(), |d| {
                        d.child(
                            Button::new("qc-cancel")
                                .small()
                                .label(tr("Отмена"))
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_work(cx))),
                        )
                    })
                    .when_some(progress.filter(|_| self.hashing), |d, (done, total)| {
                        d.child(
                            v_flex()
                                .flex_1()
                                .gap_0p5()
                                .child(div().text_xs().text_color(muted).child(trf(
                                    "Проверка: {} из {}",
                                    &[&crate::fs::format_size(done), &crate::fs::format_size(total)],
                                )))
                                .child(div().h(crate::ui::s(3.)).w_full().rounded_full().bg(border).child(
                                    div().h_full().rounded_full().bg(primary).w(relative(if total > 0 {
                                        (done as f32 / total as f32).min(1.)
                                    } else {
                                        0.
                                    })),
                                )),
                        )
                    })
                    .when(busy.is_some() && !self.hashing, |d| {
                        d.child(div().text_xs().text_color(muted).child(tr("Сканирование папок…")))
                    })
                    .when(busy.is_none(), |d| {
                        d.child(
                            div()
                                .ml_auto()
                                .text_xs()
                                .text_color(muted)
                                .child(trf("Показано {} из {}", &[&visible_count, &total_count])),
                        )
                    }),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .p_1()
                    .gap_1()
                    .child(table_header)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(if visible_count == 0 {
                                div()
                                    .size_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(empty_state(
                                        Lucide::FolderOpen,
                                        tr("Нет элементов для отображения"),
                                        None,
                                        cx,
                                    ))
                                    .into_any_element()
                            } else {
                                uniform_list("qc-list", visible_count, cx.processor(Self::render_rows))
                                    .track_scroll(&self.scroll)
                                    .size_full()
                                    .into_any_element()
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn scan_dir_reports_missing_dir_error() {
        let missing = std::env::temp_dir().join(format!("folderfox-qc-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&missing);
        let cancel = AtomicBool::new(false);
        let outcome = scan_dir(&missing, None, false, &cancel);
        assert!(outcome.dir_err.is_some(), "unreadable/missing dir must report an error");
        assert!(outcome.files.is_empty());
    }

    #[test]
    fn compare_dirs_keeps_305th_difference_and_filters() {
        let root = std::env::temp_dir().join(format!("folderfox-qc-305-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        // Quick compare checks second-resolution mtimes as well as sizes.
        let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        for i in 0..305 {
            let name = format!("file_{i:04}.txt");
            std::fs::write(left.join(&name), b"same").unwrap();
            if i == 304 {
                std::fs::write(right.join(&name), b"different-length").unwrap();
            } else {
                std::fs::write(right.join(&name), b"same").unwrap();
                for dir in [&left, &right] {
                    let file = std::fs::File::options().write(true).open(dir.join(&name)).unwrap();
                    file.set_modified(stamp).unwrap();
                }
            }
        }
        let cancel = AtomicBool::new(false);
        let outcome = compare_dirs(&left, &right, false, &cancel);
        assert!(outcome.left_err.is_none() && outcome.right_err.is_none());
        assert_eq!(outcome.rows.len(), 305);
        let diffs = filter_row_indices(&outcome.rows, true);
        assert_eq!(diffs.len(), 1);
        assert_eq!(outcome.rows[diffs[0]].rel_path, "file_0304.txt");
        assert_eq!(outcome.rows[diffs[0]].status, CompareStatus::DifferentSize);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recursive_scan_includes_nested_files_with_forward_slashes() {
        let root = std::env::temp_dir().join(format!("folderfox-qc-recursive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(left.join("sub/deeper")).unwrap();
        std::fs::create_dir_all(right.join("sub")).unwrap();
        std::fs::write(left.join("top.txt"), b"same").unwrap();
        std::fs::write(right.join("top.txt"), b"same").unwrap();
        std::fs::write(left.join("sub/nested.txt"), b"short").unwrap();
        std::fs::write(right.join("sub/nested.txt"), b"a different length").unwrap();
        std::fs::write(left.join("sub/deeper/deep.txt"), b"deep").unwrap();

        let cancel = AtomicBool::new(false);
        let flat = scan_dir(&left, None, false, &cancel);
        assert!(flat.dir_err.is_none());
        assert!(flat.files.iter().any(|f| f.rel_path == "top.txt"));
        assert!(!flat.files.iter().any(|f| f.rel_path.contains('/')), "flat scan must skip subdirectories");

        let recursive = scan_dir(&left, None, true, &cancel);
        assert!(recursive.dir_err.is_none());
        let paths: Vec<&str> = recursive.files.iter().map(|f| f.rel_path.as_str()).collect();
        assert!(paths.contains(&"top.txt"));
        assert!(paths.contains(&"sub/nested.txt"));
        assert!(paths.contains(&"sub/deeper/deep.txt"));

        let flat_cmp = compare_dirs(&left, &right, false, &cancel);
        assert!(flat_cmp.left_err.is_none() && flat_cmp.right_err.is_none());
        assert_eq!(flat_cmp.rows.len(), 1, "non-recursive compare only sees the top level");
        let deep_cmp = compare_dirs(&left, &right, true, &cancel);
        assert!(deep_cmp.left_err.is_none() && deep_cmp.right_err.is_none());
        let nested = deep_cmp
            .rows
            .iter()
            .find(|r| r.rel_path == "sub/nested.txt")
            .expect("nested file must be compared");
        assert_eq!(nested.status, CompareStatus::DifferentSize);
        let deep = deep_cmp
            .rows
            .iter()
            .find(|r| r.rel_path == "sub/deeper/deep.txt")
            .expect("deep file must be compared");
        assert_eq!(deep.status, CompareStatus::OnlyLeft);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recursive_scan_stops_when_cancelled() {
        let root = std::env::temp_dir().join(format!("folderfox-qc-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), b"a").unwrap();
        std::fs::write(root.join("sub/b.txt"), b"b").unwrap();

        let cancel = AtomicBool::new(true);
        let outcome = scan_dir(&root, None, true, &cancel);
        assert!(outcome.files.is_empty(), "a cancelled scan must stop immediately");
        assert!(outcome.dir_err.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn recursive_scan_does_not_follow_directory_symlinks() {
        let root = std::env::temp_dir().join(format!("folderfox-qc-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let left = root.join("left");
        std::fs::create_dir_all(left.join("real")).unwrap();
        std::fs::write(left.join("real/file.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(&left, left.join("loop")).unwrap();

        let cancel = AtomicBool::new(false);
        let outcome = scan_dir(&left, None, true, &cancel);
        assert!(outcome.dir_err.is_none());
        let paths: Vec<&str> = outcome.files.iter().map(|f| f.rel_path.as_str()).collect();
        assert!(paths.contains(&"real/file.txt"));
        assert!(paths.iter().all(|p| !p.starts_with("loop/")), "directory symlinks must not be followed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn copy_directions_match_row_status() {
        assert_eq!(copy_directions(CompareStatus::VerifiedEqual), (false, false));
        assert_eq!(copy_directions(CompareStatus::UnverifiedSameSizeMtime), (false, false));
        assert_eq!(copy_directions(CompareStatus::OnlyLeft), (true, false));
        assert_eq!(copy_directions(CompareStatus::OnlyRight), (false, true));
        for st in [CompareStatus::DifferentSize, CompareStatus::SameSizeDiffMtime, CompareStatus::VerifiedDifferent] {
            assert_eq!(copy_directions(st), (true, true), "differing rows offer both directions: {st:?}");
        }
    }

    #[test]
    fn join_rel_resolves_parent_destination_folder() {
        let root = Path::new("/right");
        let nested = join_rel(root, "sub/deep/file.txt");
        assert_eq!(nested, root.join("sub").join("deep").join("file.txt"));
        assert_eq!(copy_dest_dir(root, "sub/deep/file.txt"), root.join("sub").join("deep"));
        assert_eq!(copy_dest_dir(root, "top.txt"), root);
    }

    #[cfg(unix)]
    #[test]
    fn relative_copy_worker_rejects_symlink_escape() {
        let root = std::env::temp_dir().join(format!("folderfox-qc-safe-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let left = root.join("left");
        let right = root.join("right");
        let outside = root.join("outside");
        std::fs::create_dir_all(left.join("sub")).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(left.join("sub/file.txt"), b"data").unwrap();
        std::os::unix::fs::symlink(&outside, right.join("sub")).unwrap();

        let rx1 = crate::ops::copy_relative_for_window(0, left.clone(), right.clone(), "sub/file.txt".into());
        assert!(futures::executor::block_on(rx1).unwrap().is_err());
        assert!(!outside.join("file.txt").exists(), "must never write through symlinked subdir");

        let rx2 = crate::ops::copy_relative_for_window(0, left.clone(), right.clone(), "../outside/file.txt".into());
        assert!(futures::executor::block_on(rx2).unwrap().is_err());

        // Valid nested copy without symlinks succeeds cleanly.
        let clean_right = root.join("clean_right");
        std::fs::create_dir_all(&clean_right).unwrap();
        let rx3 = crate::ops::copy_relative_for_window(0, left, clean_right.clone(), "sub/file.txt".into());
        assert!(futures::executor::block_on(rx3).unwrap().is_ok());
        assert_eq!(std::fs::read(clean_right.join("sub/file.txt")).unwrap(), b"data");
        let _ = std::fs::remove_dir_all(&root);
    }
}
