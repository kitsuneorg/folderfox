//! 3-stage Duplicate File Finder modal: groups by size, head+tail hash, and full SHA-256.

use crate::ui::{CenteredDialog as _, ResizableSpec};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::{fs, hash, ops};

#[derive(Clone, Debug)]
pub struct DupeGroup {
    pub size: u64,
    pub sha256: [u8; 32],
    pub files: Vec<PathBuf>,
}

#[derive(Default)]
struct ScanProgress {
    stage: u8,
    dirs: u64,
    files: u64,
    candidates: u64,
    hashed: u64,
    done: bool,
    groups: Vec<DupeGroup>,
}

struct StopOnDrop(Arc<AtomicBool>);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// 3-stage duplicate scan under `root`:
/// 1) exact size (> 0, skipping symlinks)
/// 2) fast 4 KiB head + 4 KiB tail pre-hash for large files (> 8 KiB)
/// 3) full SHA-256 verification
pub fn scan_dupes(
    root: &Path,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u8, u64, u64, u64, u64),
) -> Vec<DupeGroup> {
    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    let mut stack = vec![root.to_path_buf()];
    let mut dirs = 0u64;
    let mut files = 0u64;

    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        dirs += 1;
        if let Ok(entries) = fs::list_dir(&dir) {
            for e in entries {
                if e.link {
                    continue;
                }
                if e.is_dir {
                    stack.push(dir.join(&e.name));
                } else if e.size > 0 {
                    files += 1;
                    by_size.entry(e.size).or_default().push(dir.join(&e.name));
                    if files.is_multiple_of(256) {
                        on_progress(1, dirs, files, 0, 0);
                    }
                }
            }
        }
    }
    on_progress(1, dirs, files, 0, 0);

    let size_buckets: Vec<(u64, Vec<PathBuf>)> = by_size.into_iter().filter(|(_, v)| v.len() >= 2).collect();
    let ht_total: u64 = size_buckets.iter().map(|(_, v)| v.len() as u64).sum();
    let mut ht_done = 0u64;
    let mut by_ht: HashMap<(u64, [u8; 32]), Vec<PathBuf>> = HashMap::new();
    on_progress(2, dirs, files, ht_total, 0);

    for (size, paths) in size_buckets {
        for p in paths {
            if cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            if let Ok(h) = hash::head_tail_hash(&p, size) {
                by_ht.entry((size, h)).or_default().push(p);
            }
            ht_done += 1;
            if ht_done.is_multiple_of(32) || ht_done == ht_total {
                on_progress(2, dirs, files, ht_total, ht_done);
            }
        }
    }

    let ht_buckets: Vec<(u64, Vec<PathBuf>)> =
        by_ht.into_iter().filter(|(_, v)| v.len() >= 2).map(|((size, _), v)| (size, v)).collect();
    let sha_total: u64 = ht_buckets.iter().map(|(_, v)| v.len() as u64).sum();
    let mut sha_done = 0u64;
    let mut by_sha: HashMap<(u64, [u8; 32]), Vec<PathBuf>> = HashMap::new();
    on_progress(3, dirs, files, sha_total, 0);

    for (size, paths) in ht_buckets {
        for p in paths {
            if cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            if let Ok(digest) = hash::sha256_file(&p, cancel) {
                by_sha.entry((size, digest)).or_default().push(p);
            }
            sha_done += 1;
            if sha_done.is_multiple_of(8) || sha_done == sha_total {
                on_progress(3, dirs, files, sha_total, sha_done);
            }
        }
    }

    let mut groups: Vec<DupeGroup> = by_sha
        .into_iter()
        .filter(|(_, v)| v.len() >= 2)
        .map(|((size, sha256), mut files)| {
            files.sort_by_cached_key(|p| {
                let mtime = std::fs::symlink_metadata(p)
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                (mtime, p.clone())
            });
            DupeGroup { size, sha256, files }
        })
        .collect();
    groups.sort_by(|a, b| {
        let wa = a.size.saturating_mul((a.files.len() - 1) as u64);
        let wb = b.size.saturating_mul((b.files.len() - 1) as u64);
        wb.cmp(&wa).then_with(|| a.sha256.cmp(&b.sha256))
    });
    groups
}

fn short_hex(bytes: &[u8; 32]) -> String {
    bytes[..6].iter().map(|b| format!("{b:02x}")).collect()
}

pub type RevealCallback = Rc<dyn Fn(PathBuf, &mut Window, &mut App)>;
pub type ChangedCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Builds an embeddable duplicate finder view for `dir`.
pub fn open_view(
    dir: PathBuf,
    reveal: RevealCallback,
    on_changed: ChangedCallback,
    cx: &mut App,
) -> Entity<DupesView> {
    cx.new(|cx| DupesView::new(dir, reveal, on_changed, cx))
}

/// Opens the duplicate finder modal for `dir`.
#[allow(dead_code)]
pub fn open(
    dir: PathBuf,
    reveal: RevealCallback,
    on_changed: ChangedCallback,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| DupesView::new(dir, reveal, on_changed, cx));
    window.open_resizable_centered(cx, ResizableSpec::design(680., 600., 460., 340.), move |dialog, _, _| {
        dialog.title(tr("Поиск дубликатов")).child(view.clone())
    });
}

pub struct DupesView {
    dir: PathBuf,
    progress: Arc<Mutex<ScanProgress>>,
    _stop: StopOnDrop,
    selected: HashSet<PathBuf>,
    deleting: bool,
    scroll: ScrollHandle,
    _poll: Option<Task<()>>,
    reveal: RevealCallback,
    on_changed: ChangedCallback,
}

impl DupesView {
    fn new(
        dir: PathBuf,
        reveal: RevealCallback,
        on_changed: ChangedCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(ScanProgress::default()));
        let scan_dir = dir.clone();
        let scan_prog = progress.clone();
        let scan_cancel = cancel.clone();
        if std::thread::Builder::new()
            .name("folderfox-dupes".into())
            .spawn(move || {
                let groups = scan_dupes(&scan_dir, &scan_cancel, |stage, dirs, files, cand, hashed| {
                    let mut p = scan_prog.lock().unwrap_or_else(|e| e.into_inner());
                    p.stage = stage;
                    p.dirs = dirs;
                    p.files = files;
                    p.candidates = cand;
                    p.hashed = hashed;
                });
                let mut p = scan_prog.lock().unwrap_or_else(|e| e.into_inner());
                p.groups = groups;
                p.done = true;
            })
            .is_err()
        {
            progress.lock().unwrap_or_else(|e| e.into_inner()).done = true;
        }
        let watch = progress.clone();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                let done = watch.lock().unwrap_or_else(|e| e.into_inner()).done;
                if this.update(cx, |_, cx| cx.notify()).is_err() || done {
                    break;
                }
            }
        });
        Self {
            dir,
            progress,
            _stop: StopOnDrop(cancel),
            selected: HashSet::new(),
            deleting: false,
            scroll: ScrollHandle::new(),
            _poll: Some(poll),
            reveal,
            on_changed,
        }
    }

    fn select_copies(&mut self, cx: &mut Context<Self>) {
        let p = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        self.selected.clear();
        for g in &p.groups {
            for f in g.files.iter().skip(1) {
                self.selected.insert(f.clone());
            }
        }
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        cx.notify();
    }

    fn trash_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.deleting || self.selected.is_empty() {
            return;
        }
        // Every group keeps at least one file that is still there with the
        // scanned size: a fully checked group is refused, not emptied.
        let orphaned = {
            let p = self.progress.lock().unwrap_or_else(|e| e.into_inner());
            p.groups.iter().any(|g| {
                g.files.iter().any(|f| self.selected.contains(f))
                    && !g.files.iter().any(|f| {
                        !self.selected.contains(f) && std::fs::metadata(f).is_ok_and(|m| m.len() == g.size)
                    })
            })
        };
        if orphaned {
            window.push_notification(tr("Оставьте хотя бы один файл в каждой группе"), cx);
            return;
        }
        let paths: Vec<PathBuf> = self.selected.iter().cloned().collect();
        self.deleting = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let sent = paths.clone();
            let res = cx.background_spawn(async move { ops::trash_paths(&sent) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.deleting = false;
                match res {
                    Ok(()) => {
                        let count = paths.len();
                        let trashed: HashSet<PathBuf> = paths.into_iter().collect();
                        {
                            let mut p = this.progress.lock().unwrap_or_else(|e| e.into_inner());
                            for g in &mut p.groups {
                                g.files.retain(|f| !trashed.contains(f) && std::fs::symlink_metadata(f).is_ok());
                            }
                            p.groups.retain(|g| g.files.len() >= 2);
                        }
                        this.selected.retain(|f| !trashed.contains(f));
                        (this.on_changed)(window, cx);
                        window.push_notification(trf("Копии отправлены в корзину ({})", &[&count]), cx);
                    }
                    Err(e) => window.push_notification(crate::i18n::say(&e), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for DupesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, fg, accent) = (theme.border, theme.muted_foreground, theme.foreground, theme.accent);
        let (stage, dirs, files, cand, hashed, done, groups) = {
            let p = self.progress.lock().unwrap_or_else(|e| e.into_inner());
            (p.stage, p.dirs, p.files, p.candidates, p.hashed, p.done, p.groups.clone())
        };
        let total_wasted: u64 = groups
            .iter()
            .fold(0u64, |acc, g| acc.saturating_add(g.size.saturating_mul((g.files.len() - 1) as u64)));
        let status = if !done {
            match stage {
                2 => trf("Этап 2/3 · быстрая проверка ({}/{})", &[&hashed, &cand]),
                3 => trf("Этап 3/3 · SHA-256 ({}/{})", &[&hashed, &cand]),
                _ => trf("Этап 1/3 · обход папок (папок {}, файлов {})", &[&dirs, &files]),
            }
        } else if groups.is_empty() {
            tr("Дубликаты не найдены").to_string()
        } else {
            trf("Групп: {} · можно освободить {}", &[&groups.len(), &fs::format_size(total_wasted)])
        };
        let sel_count = self.selected.len();
        let dir = self.dir.clone();

        v_flex()
            .size_full()
            .flex_1()
            .min_h_0()
            .gap_3()
            .w_full()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().text_xs().text_color(muted).truncate().child(status))
                    .child(
                        Button::new("dupes-select-copies")
                            .xsmall()
                            .label(tr("Выбрать копии"))
                            .disabled(!done || groups.is_empty() || self.deleting)
                            .on_click(cx.listener(|this, _, _, cx| this.select_copies(cx))),
                    )
                    .child(
                        Button::new("dupes-clear")
                            .xsmall()
                            .label(tr("Снять выбор"))
                            .disabled(sel_count == 0 || self.deleting)
                            .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
                    )
                    .child(
                        Button::new("dupes-trash")
                            .xsmall()
                            .danger()
                            .label(trf("В корзину ({})", &[&sel_count]))
                            .disabled(sel_count == 0 || self.deleting)
                            .on_click(cx.listener(|this, _, window, cx| this.trash_selected(window, cx))),
                    ),
            )
            .child(
                v_flex()
                    .id("dupes-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .gap_2()
                    .when(groups.is_empty() && !done, |d| {
                        d.child(div().py_6().text_sm().text_color(muted).child(tr("Сканирование…")))
                    })
                    .children(groups.into_iter().enumerate().map(|(gi, g)| {
                        let wasted = g.size.saturating_mul((g.files.len() - 1) as u64);
                        let header = trf(
                            "{} × {} (потери: {}) · {}",
                            &[&g.files.len(), &fs::format_size(g.size), &fs::format_size(wasted), &short_hex(&g.sha256)],
                        );
                        v_flex()
                            .id(("dupe-group", gi))
                            .p_2()
                            .gap_1()
                            .rounded_md()
                            .border_1()
                            .border_color(border)
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(header))
                            .children(g.files.into_iter().enumerate().map(|(fi, path)| {
                                let checked = self.selected.contains(&path);
                                let rel = path
                                    .strip_prefix(&dir)
                                    .map(|r| r.display().to_string())
                                    .unwrap_or_else(|_| path.display().to_string());
                                let p_chk = path.clone();
                                let p_rev = path;
                                h_flex()
                                    .id(("dupe-file", gi * 10_000 + fi))
                                    .gap_2()
                                    .px_1()
                                    .py_0p5()
                                    .rounded_sm()
                                    .items_center()
                                    .hover(move |s| s.bg(accent))
                                    .child(
                                        Checkbox::new(("dupe-chk", gi * 10_000 + fi))
                                            .checked(checked)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if !this.selected.remove(&p_chk) {
                                                    this.selected.insert(p_chk.clone());
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id(("dupe-path", gi * 10_000 + fi))
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(fg)
                                            .cursor_pointer()
                                            .child(rel)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let reveal = this.reveal.clone();
                                                let target = p_rev.clone();
                                                window.close_dialog(cx);
                                                reveal(target, window, cx);
                                            })),
                                    )
                            }))
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn finds_true_duplicates_and_rejects_same_size_different_content() {
        let dir = std::env::temp_dir().join(format!("folderfox-dupes-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();

        let payload = vec![b'A'; 4096];
        let mut alt = payload.clone();
        alt[2048] = b'B'; // same size and same head/tail, differs in middle -> caught by Stage 3!

        std::fs::write(dir.join("a.bin"), &payload).unwrap();
        std::fs::write(dir.join("sub/b.bin"), &payload).unwrap();
        std::fs::write(dir.join("c_diff_mid.bin"), &alt).unwrap();
        std::fs::write(dir.join("empty.txt"), b"").unwrap();
        std::fs::write(dir.join("empty2.txt"), b"").unwrap();

        let cancel = AtomicBool::new(false);
        let groups = scan_dupes(&dir, &cancel, |_, _, _, _, _| {});
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].size, 4096);
        assert_eq!(groups[0].files.len(), 2);
        assert!(groups[0].files.iter().all(|p| !p.ends_with("c_diff_mid.bin")));
    }

    #[test]
    fn large_files_use_head_tail_prehash_and_full_hash() {
        let dir = std::env::temp_dir().join(format!("folderfox-dupes-large-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        const SIZE: usize = 64 * 1024;
        let base = vec![b'Q'; SIZE];
        let mut tail_diff = base.clone();
        tail_diff[SIZE - 100] = b'Z'; // inside the last 4 KiB -> rejected by stage 2
        let mut middle_diff = base.clone();
        middle_diff[SIZE / 2] = b'Z'; // outside head/tail -> rejected only by full SHA-256

        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        let tail = dir.join("tail_diff.bin");
        let middle = dir.join("middle_diff.bin");
        std::fs::write(&a, &base).unwrap();
        std::fs::write(&b, &base).unwrap();
        std::fs::write(&tail, &tail_diff).unwrap();
        std::fs::write(&middle, &middle_diff).unwrap();

        // Stage 2 fingerprint: equal head and tail survive, tail diff is rejected.
        let ha = hash::head_tail_hash(&a, SIZE as u64).unwrap();
        assert_eq!(ha, hash::head_tail_hash(&b, SIZE as u64).unwrap());
        assert_eq!(ha, hash::head_tail_hash(&middle, SIZE as u64).unwrap());
        assert_ne!(ha, hash::head_tail_hash(&tail, SIZE as u64).unwrap());

        let cancel = AtomicBool::new(false);
        let groups = scan_dupes(&dir, &cancel, |_, _, _, _, _| {});
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].size, SIZE as u64);
        let mut files = groups[0].files.clone();
        files.sort();
        assert_eq!(files, vec![a, b]);
    }
}
