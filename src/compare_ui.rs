//! Quick Compare modal (`FEN-031.2`): compares two folders using
//! `folderfox_core::compare::compare_sets`, clearly separating metadata-only
//! matches (`UnverifiedSameSizeMtime`) from SHA-256 `VerifiedEqual`.

use crate::ui::{CenteredDialog as _, ResizableSpec};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use folderfox_core::compare::{CompareRow, CompareStatus, FileFingerprint, compare_sets};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, h_flex, v_flex};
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

pub struct QuickCompareModal {
    left_dir: PathBuf,
    right_dir: PathBuf,
    rows: Vec<CompareRow>,
    visible_indices: Vec<usize>,
    only_diffs: bool,
    left_err: Option<String>,
    right_err: Option<String>,
    skipped_items: usize,
    hash_errors: usize,
    verified: bool,
    scroll: UniformListScrollHandle,
    /// The running scan/hash (None = idle) and whether it hashes (else scans).
    work: Option<Arc<Work>>,
    hashing: bool,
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
    let view = cx.new(|cx| QuickCompareModal::new(left_dir, right_dir, cx));
    window.open_resizable_centered(cx, ResizableSpec::design(720., 600., 480., 320.), move |dialog, _, _| {
        dialog
            .title(tr("Быстрое сравнение папок"))
            .child(view.clone())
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

fn scan_dir(dir: &Path, hashes: Option<&HashMap<String, ([u8; 32], FileMetaStamp)>>) -> ScanOutcome {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            return ScanOutcome {
                files: Vec::new(),
                dir_err: Some(e.to_string()),
                skipped: 0,
            };
        }
    };
    let mut out = Vec::new();
    let mut skipped = 0usize;
    for entry in rd {
        let Ok(entry) = entry else {
            skipped += 1;
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            skipped += 1;
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let raw_name = entry.file_name();
        let name = raw_name.to_string_lossy().into_owned();
        let mtime_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        let hash_key = exact_name_key(&raw_name);
        let cur_stamp = FileMetaStamp::of(&meta);
        // Only attach a previously computed hash if the file's identity and
        // metadata still match what was hashed.
        let content_hash = hashes
            .and_then(|m| m.get(&hash_key))
            .filter(|(_, stamped)| *stamped == cur_stamp)
            .map(|(h, _)| *h);
        out.push(FileFingerprint {
            rel_path: name,
            size: meta.len(),
            mtime_secs,
            content_hash,
        });
    }
    ScanOutcome {
        files: out,
        dir_err: None,
        skipped,
    }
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
fn compare_dirs(left: &Path, right: &Path) -> CompareOutcome {
    let l = scan_dir(left, None);
    let r = scan_dir(right, None);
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
fn compare_hashed(left: &Path, right: &Path, names: &[String], w: &Work) -> CompareOutcome {
    let size = |dir: &Path, n: &String| std::fs::metadata(dir.join(n)).map_or(0, |m| m.len());
    let total: u64 = names.iter().map(|n| size(left, n) + size(right, n)).sum();
    w.total.store(total, Ordering::Relaxed);
    let (mut lh, mut rh) = (HashMap::new(), HashMap::new());
    let mut hash_errors = 0usize;
    for n in names {
        let lp = left.join(n);
        let rp = right.join(n);
        let key = exact_name_key(std::ffi::OsStr::new(n));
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
    let l = scan_dir(left, Some(&lh));
    let r = scan_dir(right, Some(&rh));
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
        CompareStatus::DifferentSize => (tr("Разный размер"), danger),
        CompareStatus::SameSizeDiffMtime => (tr("Разные даты"), warning),
        CompareStatus::UnverifiedSameSizeMtime => (tr("Совпадает размер/дата (не проверено)"), muted),
        CompareStatus::VerifiedEqual => (tr("Идентичны (SHA-256)"), success),
        CompareStatus::VerifiedDifferent => (tr("Разное содержимое (SHA-256)"), danger),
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
            left_err: None,
            right_err: None,
            skipped_items: 0,
            hash_errors: 0,
            verified: false,
            scroll: UniformListScrollHandle::new(),
            work: None,
            hashing: false,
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
        self.verified = false;
        self.start(false, move |_| compare_dirs(&l, &r), cx);
        cx.notify();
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
        if self.work.is_some() {
            return;
        }
        let names: Vec<String> = self
            .rows
            .iter()
            .filter(|r| matches!(r.status, CompareStatus::UnverifiedSameSizeMtime | CompareStatus::SameSizeDiffMtime))
            .map(|r| r.rel_path.clone())
            .collect();
        let (l, r) = (self.left_dir.clone(), self.right_dir.clone());
        self.start(true, move |w| compare_hashed(&l, &r, &names, w), cx);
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
        let (muted, success, danger, warning) = (theme.muted_foreground, theme.success, theme.danger, theme.warning);
        let mut out = Vec::with_capacity(range.len());
        for vis_i in range {
            let Some(&row_i) = self.visible_indices.get(vis_i) else {
                continue;
            };
            let r = &self.rows[row_i];
            let (label, color) = status_badge(r.status, muted, success, danger, warning);
            out.push(
                h_flex()
                    .h(crate::ui::s(22.))
                    .px_1()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .child(div().flex_1().truncate().child(r.rel_path.clone()))
                    .child(div().text_color(color).flex_shrink_0().child(label))
                    .into_any_element(),
            );
        }
        out
    }
}

impl Render for QuickCompareModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, warning, danger, primary) = (
            theme.muted_foreground,
            theme.border,
            theme.warning,
            theme.danger,
            theme.primary,
        );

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
        let has_errors = !warnings.is_empty();
        let banner_color = if self.left_err.is_some() || self.right_err.is_some() { danger } else { warning };

        let visible_count = self.visible_indices.len();
        let total_count = self.rows.len();

        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .p_2()
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(trf("Слева: {}  |  Справа: {}", &[&self.left_dir.display(), &self.right_dir.display()])),
            )
            .when(has_errors, |d| {
                d.child(
                    h_flex()
                        .gap_2()
                        .p_2()
                        .items_center()
                        .rounded_md()
                        .border_1()
                        .border_color(banner_color.opacity(0.5))
                        .bg(banner_color.opacity(0.1))
                        .child(
                            v_flex()
                                .flex_1()
                                .gap_0p5()
                                .children(warnings.into_iter().map(|msg| div().text_xs().text_color(banner_color).child(msg))),
                        )
                        .child(
                            Button::new("qc-retry")
                                .small()
                                .disabled(busy.is_some())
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
                            .disabled(busy.is_some())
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
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .p_1()
                    .child(if visible_count == 0 {
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .text_color(muted)
                            .child(tr("Нет элементов для отображения"))
                            .into_any_element()
                    } else {
                        uniform_list("qc-list", visible_count, cx.processor(Self::render_rows))
                            .track_scroll(&self.scroll)
                            .size_full()
                            .into_any_element()
                    }),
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
        let outcome = scan_dir(&missing, None);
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
        let outcome = compare_dirs(&left, &right);
        assert!(outcome.left_err.is_none() && outcome.right_err.is_none());
        assert_eq!(outcome.rows.len(), 305);
        let diffs = filter_row_indices(&outcome.rows, true);
        assert_eq!(diffs.len(), 1);
        assert_eq!(outcome.rows[diffs[0]].rel_path, "file_0304.txt");
        assert_eq!(outcome.rows[diffs[0]].status, CompareStatus::DifferentSize);
        let _ = std::fs::remove_dir_all(&root);
    }
}
