//! Quick Compare modal (`FEN-031.2`): compares two folders using
//! `folderfox_core::compare::compare_sets`, clearly separating metadata-only
//! matches (`UnverifiedSameSizeMtime`) from SHA-256 `VerifiedEqual`.

use crate::ui::CenteredDialog as _;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use folderfox_core::compare::{CompareRow, CompareStatus, FileFingerprint, compare_sets};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};

/// A background scan or hash run: progress counters, cancel flag, result.
#[derive(Default)]
struct Work {
    cancel: AtomicBool,
    total: AtomicU64,
    done: AtomicU64,
    result: Mutex<Option<Vec<CompareRow>>>,
}

pub struct QuickCompareModal {
    left_dir: PathBuf,
    right_dir: PathBuf,
    rows: Vec<CompareRow>,
    verified: bool,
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
    window.open_centered(cx, move |dialog, _, _| {
        dialog
            .title(tr("Быстрое сравнение папок"))
            .w(crate::ui::s(720.))
            .child(view.clone())
    });
}

fn scan_dir(dir: &Path, hashes: Option<&HashMap<String, [u8; 32]>>) -> Vec<FileFingerprint> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let mtime_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        let hash_key = if cfg!(windows) { crate::util::name_key(&name) } else { name.clone() };
        let content_hash = hashes.and_then(|m| m.get(&hash_key).copied());
        out.push(FileFingerprint {
            rel_path: name,
            size: meta.len(),
            mtime_secs,
            content_hash,
        });
    }
    out
}

/// SHA-256 of a file; `done` grows per chunk, `None` on error or cancel.
fn sha256_file(path: &Path, cancel: &AtomicBool, done: &AtomicU64) -> Option<[u8; 32]> {
    use sha2::{Digest as _, Sha256};
    use std::io::Read as _;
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
    Some(h.finalize().into())
}

/// Scans both folders and compares them by metadata.
fn compare_dirs(left: &Path, right: &Path) -> Vec<CompareRow> {
    compare_sets(&scan_dir(left, None), &scan_dir(right, None), cfg!(windows))
}

/// Hashes the `names` present in both folders (progress by bytes) and compares again.
fn compare_hashed(left: &Path, right: &Path, names: &[String], w: &Work) -> Vec<CompareRow> {
    let size = |dir: &Path, n: &String| std::fs::metadata(dir.join(n)).map_or(0, |m| m.len());
    let total: u64 = names.iter().map(|n| size(left, n) + size(right, n)).sum();
    w.total.store(total, Ordering::Relaxed);
    let (mut lh, mut rh) = (HashMap::new(), HashMap::new());
    for n in names {
        let key = if cfg!(windows) { crate::util::name_key(n) } else { n.clone() };
        if let Some(h) = sha256_file(&left.join(n), &w.cancel, &w.done) {
            lh.insert(key.clone(), h);
        }
        if let Some(h) = sha256_file(&right.join(n), &w.cancel, &w.done) {
            rh.insert(key, h);
        }
        if w.cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
    }
    compare_sets(&scan_dir(left, Some(&lh)), &scan_dir(right, Some(&rh)), cfg!(windows))
}

impl QuickCompareModal {
    fn new(left_dir: PathBuf, right_dir: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut m = Self {
            left_dir: left_dir.clone(),
            right_dir: right_dir.clone(),
            rows: Vec::new(),
            verified: false,
            work: None,
            hashing: false,
            _task: None,
        };
        m.start(false, move |_| compare_dirs(&left_dir, &right_dir), cx);
        m
    }

    /// Runs `job` on its own thread; a timer task shows progress and picks up the result.
    fn start(&mut self, hashing: bool, job: impl FnOnce(&Work) -> Vec<CompareRow> + Send + 'static, cx: &mut Context<Self>) {
        let work = Arc::new(Work::default());
        self.work = Some(work.clone());
        self.hashing = hashing;
        let w = work.clone();
        std::thread::spawn(move || {
            let rows = job(&w);
            *w.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(rows);
        });
        self._task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
                let finished = this.update(cx, |this, cx| {
                    let rows = work.result.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(rows) = rows {
                        if !work.cancel.load(Ordering::Relaxed) {
                            this.rows = rows;
                            this.verified |= this.hashing;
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
}

impl Render for QuickCompareModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, success, danger, warning) = (
            theme.muted_foreground,
            theme.border,
            theme.success,
            theme.danger,
            theme.warning,
        );

        let status_badge = |st: CompareStatus| -> (&'static str, Hsla) {
            match st {
                CompareStatus::OnlyLeft => (tr("Только слева"), warning),
                CompareStatus::OnlyRight => (tr("Только справа"), warning),
                CompareStatus::DifferentSize => (tr("Разный размер"), danger),
                CompareStatus::SameSizeDiffMtime => (tr("Разные даты"), warning),
                CompareStatus::UnverifiedSameSizeMtime => (tr("Совпадает размер/дата (не проверено)"), muted),
                CompareStatus::VerifiedEqual => (tr("Идентичны (SHA-256)"), success),
                CompareStatus::VerifiedDifferent => (tr("Разное содержимое (SHA-256)"), danger),
            }
        };

        let busy = self.work.clone();
        let progress = busy.as_ref().map(|w| (w.done.load(Ordering::Relaxed), w.total.load(Ordering::Relaxed)));
        let primary = theme.primary;
        v_flex()
            .gap_2()
            .p_2()
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(trf("Слева: {}  |  Справа: {}", &[&self.left_dir.display(), &self.right_dir.display()])),
            )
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
                    .when(busy.is_some(), |d| {
                        d.child(
                            Button::new("qc-cancel").small().label(tr("Отмена")).on_click(cx.listener(|this, _, _, cx| this.cancel_work(cx))),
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
                    }),
            )
            .child(
                v_flex()
                    .id("qc-list")
                    .max_h(crate::ui::s(360.))
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .p_2()
                    .gap_1()
                    .children(self.rows.iter().take(300).map(|r| {
                        let (label, color) = status_badge(r.status);
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_xs()
                            .child(div().flex_1().truncate().child(r.rel_path.clone()))
                            .child(div().text_color(color).flex_shrink_0().child(label))
                    })),
            )
    }
}
