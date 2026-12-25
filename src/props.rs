//! "Свойства" (Alt+Enter, context menu): what is known about the selected
//! items, in a dialog. Facts are read off the UI thread; folder sizes are
//! counted live by the same walk as the folder preview.

use crate::ui::{CenteredDialog as _, ResizableSpec};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::fs;
use crate::i18n::{tr, trf};
use crate::preview::{Cancel, FolderStats, walk_into};

#[derive(Clone)]
struct IndexInfo {
    dir: PathBuf,
    excluded: bool,
    by_parent: bool,
    exists: bool,
}

/// Facts that don't change while the dialog is open.
#[derive(Default)]
struct Facts {
    rows: Vec<(String, String)>,
    /// Folders whose contents are counted.
    dirs: Vec<PathBuf>,
    /// Selected files: count and bytes.
    files: u64,
    file_bytes: u64,
    index: Option<IndexInfo>,
    single_file: Option<(PathBuf, u64)>,
    /// Windows: selected regular files carrying a Mark-of-the-Web `Zone.Identifier`.
    motw_paths: Vec<PathBuf>,
    /// Some selected files were beyond the MOTW probe/list limit.
    motw_truncated: bool,
}

pub struct Props {
    paths: Vec<PathBuf>,
    facts: Arc<Mutex<Option<Facts>>>,
    stats: Arc<Mutex<FolderStats>>,
    hashes: Arc<Mutex<Option<Result<crate::hash::FileHashes, String>>>>,
    unblock_running: bool,
    hash_progress: Arc<AtomicU64>,
    hash_running: Arc<AtomicBool>,
    hash_cancel: Arc<AtomicBool>,
    hash_compare: Entity<InputState>,
    _cancel: Cancel,
    _hash_cancel: Cancel,
    _poll: Task<()>,
    _hash_poll: Option<Task<()>>,
}

/// Opens the dialog for `paths`.
pub fn open(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    let title: SharedString = match paths.as_slice() {
        [one] => trf("Свойства: {}", &[&fs::display_name(one)]).into(),
        many => trf("Свойства: объектов {}", &[&many.len()]).into(),
    };
    let view = cx.new(|cx| Props::new(paths, window, cx));
    window.open_resizable_centered(cx, ResizableSpec::design(580., 560., 420., 320.), move |dialog, _, _| {
        dialog.title(title.clone()).child(view.clone())
    });
}

impl Props {
    fn new(paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let facts = Arc::new(Mutex::new(None));
        let stats = Arc::new(Mutex::new(FolderStats::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let hashes = Arc::new(Mutex::new(None));
        let hash_progress = Arc::new(AtomicU64::new(0));
        let hash_running = Arc::new(AtomicBool::new(false));
        let hash_cancel = Arc::new(AtomicBool::new(false));
        let hash_compare = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Сравнить с хешем…")));
        {
            let (paths, facts, stats, cancel) = (paths.clone(), facts.clone(), stats.clone(), cancel.clone());
            std::thread::Builder::new()
                .name("folderfox-props".into())
                .spawn(move || {
                    let f = read_facts(&paths);
                    let dirs = f.dirs.clone();
                    *facts.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
                    for dir in dirs {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let _ = walk_into(dir, &stats, &cancel);
                    }
                    stats.lock().unwrap_or_else(|e| e.into_inner()).done = true;
                })
                .ok();
        }
        // Redraw while the folders are being counted.
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let Ok(done) = this.update(cx, |p, cx| {
                    cx.notify();
                    p.facts.lock().unwrap_or_else(|e| e.into_inner()).is_some()
                        && p.stats.lock().unwrap_or_else(|e| e.into_inner()).done
                }) else {
                    return;
                };
                if done {
                    return;
                }
            }
        });
        Self {
            paths,
            facts,
            stats,
            hashes,
            unblock_running: false,
            hash_progress,
            hash_running,
            hash_cancel: hash_cancel.clone(),
            hash_compare,
            _cancel: Cancel(cancel),
            _hash_cancel: Cancel(hash_cancel),
            _poll: poll,
            _hash_poll: None,
        }
    }

    fn start_hashes(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.hash_running.swap(true, Ordering::SeqCst) {
            return;
        }
        self.hash_cancel.store(false, Ordering::SeqCst);
        self.hash_progress.store(0, Ordering::Relaxed);
        *self.hashes.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let hashes = self.hashes.clone();
        let cancel = self.hash_cancel.clone();
        let progress = self.hash_progress.clone();
        let running = self.hash_running.clone();
        std::thread::Builder::new()
            .name("folderfox-hash".into())
            .spawn(move || {
                let res = crate::hash::compute_file_hashes(&path, &cancel, &progress);
                *hashes.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
                running.store(false, Ordering::SeqCst);
            })
            .ok();
        self._hash_poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                let Ok(done) = this.update(cx, |p, cx| {
                    cx.notify();
                    !p.hash_running.load(Ordering::Relaxed)
                }) else {
                    return;
                };
                if done {
                    return;
                }
            }
        }));
        cx.notify();
    }

    fn unblock_motw(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if self.unblock_running || paths.is_empty() {
            return;
        }
        self.unblock_running = true;
        cx.notify();
        let facts = self.facts.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (done, err) = cx.background_spawn(async move { unblock_motw_paths(&paths) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.unblock_running = false;
                if !done.is_empty()
                    && let Some(f) = facts.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                {
                    f.motw_paths.retain(|p| !done.contains(p));
                }
                if let Some(message) = unblock_notice(done.len(), err.as_deref()) {
                    window.push_notification(message, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_index_info(&self, dir: PathBuf, cx: &mut Context<Self>) {
        let facts = self.facts.clone();
        cx.spawn(async move |this, cx| {
            let info = cx.background_executor().spawn(async move { read_index_info(&dir) }).await;
            let _ = this.update(cx, |_, cx| {
                if let Some(f) = facts.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    f.index = Some(info);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// "1,2 ГБ (1 234 567 байт)" and the counts, live.
    fn size_rows(&self, f: &Facts) -> Vec<(String, String)> {
        let s = self.stats.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = f.file_bytes.saturating_add(s.bytes);
        let counting = !f.dirs.is_empty() && !s.done;
        let mut size = format!("{} ({} {})", fs::format_size(bytes), group_digits(bytes), tr("байт"));
        if counting {
            size.push_str(&format!(" — {}", tr("считается…")));
        }
        let mut rows = vec![(tr("Размер").to_string(), size)];
        if !f.dirs.is_empty() {
            let files = f.files.saturating_add(s.total_files);
            let dirs = s.total_dirs.saturating_add(if self.paths.len() > 1 { f.dirs.len() as u64 } else { 0 });
            let mut text = trf("файлов: {}, папок: {}", &[&files, &dirs]);
            if s.unreadable > 0 {
                text.push_str(&trf(" (нет доступа к папкам: {})", &[&s.unreadable]));
            }
            rows.push((tr("Содержит").to_string(), text));
            if self.paths.len() == 1 {
                rows.push((tr("Прямо внутри").to_string(), trf("файлов: {}, папок: {}", &[&s.files, &s.dirs])));
            }
            // What the folders hold, by kind, biggest first.
            let mut kinds: Vec<_> = s.by_kind.iter().map(|(k, v)| (k.label(), *v)).collect();
            kinds.sort_by(|a, b| b.1.1.cmp(&a.1.1).then(b.1.0.cmp(&a.1.0)));
            if !kinds.is_empty() {
                let text = kinds
                    .iter()
                    .take(8)
                    .map(|(label, (count, bytes))| format!("{label}: {count} · {}", fs::format_size(*bytes)))
                    .collect::<Vec<_>>()
                    .join("\n");
                rows.push((tr("По типам").to_string(), text));
            }
        }
        rows
    }
}

impl Render for Props {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let facts = self.facts.lock().unwrap_or_else(|e| e.into_inner());
        let mut list = v_flex().gap_1();
        let mut index_info = None;
        let mut single_file = None;
        let mut motw_paths: Vec<PathBuf> = Vec::new();
        let mut motw_truncated = false;
        match facts.as_ref() {
            None => list = list.child(div().text_sm().text_color(muted).child(tr("Читается…"))),
            Some(f) => {
                index_info = f.index.clone();
                single_file = f.single_file.clone();
                motw_paths = f.motw_paths.clone();
                motw_truncated = f.motw_truncated;
                // The size goes after the name, type and location rows.
                let (head, tail) = f.rows.split_at(f.rows.len().min(3));
                for (label, value) in head.iter().cloned().chain(self.size_rows(f)).chain(tail.iter().cloned()) {
                    list = list.child(
                        h_flex()
                            .gap_3()
                            .items_start()
                            .child(div().w(crate::ui::s(130.)).flex_shrink_0().text_sm().text_color(muted).child(label))
                            .child(div().flex_1().min_w_0().text_sm().child(value)),
                    );
                }
            }
        }
        drop(facts);

        let index_row = index_info.map(|info| index_controls(info, muted, cx));
        let motw_row = (!motw_paths.is_empty() || motw_truncated).then(|| {
            let paths = motw_paths;
            let busy = self.unblock_running;
            let truncated = motw_truncated;
            if paths.is_empty() {
                return h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted)
                            .child(trf("Проверены первые {} файлов", &[&MAX_MOTW_CHECK])),
                    )
                    .into_any_element();
            }
            let label: String = if paths.len() > 1 {
                trf("Файлов из интернета (Mark of the Web): {}", &[&paths.len()])
            } else {
                tr("Файл получен из интернета (Mark of the Web)").to_string()
            };
            h_flex()
                .gap_2()
                .items_center()
                .child(div().flex_1().min_w_0().text_sm().child(label))
                .when(truncated, |d| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .child(trf("Проверены первые {} файлов", &[&MAX_MOTW_CHECK])),
                    )
                })
                .child(
                    Button::new("props-unblock")
                        .small()
                        .disabled(busy)
                        .label(tr("Разблокировать"))
                        .on_click(cx.listener(move |this, _, window, cx| this.unblock_motw(paths.clone(), window, cx))),
                )
                .into_any_element()
        });
        let hash_section = single_file.map(|(path, total)| self.render_hashes(path, total, cx));

        let paths = self.paths.clone();
        v_flex()
            .size_full()
            .min_h_0()
            .gap_3()
            .child(
                v_flex()
                    .id("props-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap_3()
                    .child(list)
                    .children(motw_row)
                    .children(index_row)
                    .when_some(hash_section, |d, hs| {
                        d.child(div().h(px(1.)).bg(border)).child(hs)
                    }),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("props-copy").label(tr("Копировать путь")).on_click(move |_, window, cx| {
                        let text = paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n");
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        window.push_notification(tr("Путь скопирован"), cx);
                    }))
                    .child(
                        Button::new("props-close")
                            .primary()
                            .label(tr("Закрыть"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    }
}

impl Props {
    fn render_hashes(&self, path: PathBuf, total: u64, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, fg, green, red) = (theme.muted_foreground, theme.foreground, theme.green, theme.red);
        let running = self.hash_running.load(Ordering::Relaxed);
        let done = self.hash_progress.load(Ordering::Relaxed);
        let res = self.hashes.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let compare_val = self.hash_compare.read(cx).value().to_string();

        let mut box_el = v_flex().gap_2().child(
            h_flex()
                .gap_2()
                .items_center()
                .child(div().w(crate::ui::s(130.)).flex_shrink_0().text_sm().text_color(muted).child(tr("Контрольные суммы")))
                .when(!running && res.is_none(), |d| {
                    let p = path.clone();
                    d.child(
                        Button::new("props-calc-hash")
                            .small()
                            .label(tr("Посчитать хеши"))
                            .on_click(cx.listener(move |this, _, _, cx| this.start_hashes(p.clone(), cx))),
                    )
                })
                .when(running, |d| {
                    let pct = (done.min(total) * 100)
                        .checked_div(total)
                        .map_or(100, |v| v as u32);
                    let cancel = self.hash_cancel.clone();
                    d.child(div().flex_1().text_xs().text_color(muted).child(trf("Считается… {}%", &[&pct])))
                        .child(
                            Button::new("props-cancel-hash")
                                .xsmall()
                                .ghost()
                                .label(tr("Отмена"))
                                .on_click(move |_, _, _| cancel.store(true, Ordering::SeqCst)),
                        )
                })
                .when(!running && res.is_some(), |d| {
                    let p = path.clone();
                    d.child(
                        Button::new("props-recalc-hash")
                            .xsmall()
                            .ghost()
                            .label(tr("Пересчитать"))
                            .on_click(cx.listener(move |this, _, _, cx| this.start_hashes(p.clone(), cx))),
                    )
                }),
        );

        if let Some(Ok(h)) = res {
            let hash_row = |id: &'static str, label: &'static str, val: String| {
                let copy_val = val.clone();
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().w(crate::ui::s(130.)).flex_shrink_0().text_xs().text_color(muted).child(label))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(fg)
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(val),
                    )
                    .child(
                        Button::new(id)
                            .xsmall()
                            .ghost()
                            .icon(IconName::Copy)
                            .tooltip(tr("Копировать"))
                            .on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_val.clone()));
                                window.push_notification(tr("Хеш скопирован"), cx);
                            }),
                    )
            };
            let matched = crate::hash::match_hash(&h, &compare_val);
            box_el = box_el
                .child(hash_row("copy-sha512", "SHA-512", h.sha512.clone()))
                .child(hash_row("copy-sha384", "SHA-384", h.sha384.clone()))
                .child(hash_row("copy-sha256", "SHA-256", h.sha256.clone()))
                .child(hash_row("copy-md5", "MD5", h.md5.clone()))
                .child(hash_row("copy-crc32", "CRC32", h.crc32.clone()))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().w(crate::ui::s(130.)).flex_shrink_0())
                        .child(div().flex_1().min_w_0().child(Input::new(&self.hash_compare).small()))
                        .when(!compare_val.trim().is_empty(), |d| {
                            d.child(match matched {
                                Some(alg) => div().text_xs().text_color(green).child(trf("Совпадает ({})", &[&alg])),
                                None => div().text_xs().text_color(red).child(tr("Не совпадает")),
                            })
                        }),
                );
        } else if let Some(Err(err)) = res {
            box_el = box_el.child(div().text_xs().text_color(red).child(crate::i18n::say(&err)));
        }

        box_el.into_any_element()
    }
}

fn read_index_info(dir: &Path) -> IndexInfo {
    let excluded = crate::index::is_excluded(dir);
    let by_parent = excluded && !crate::index::config().excluded.iter().any(|e| crate::util::path_eq(e, dir));
    let exists = crate::index::exists();
    IndexInfo { dir: dir.to_path_buf(), excluded, by_parent, exists }
}

/// "Индекс FolderFox" row of a folder: leave it out / take it back, scan again.
fn index_controls(info: IndexInfo, muted: Hsla, cx: &mut Context<Props>) -> AnyElement {
    let report = |r: Result<(), String>, window: &mut Window, cx: &mut App| match r {
        Ok(()) => window.push_notification(tr("Индекс обновляется в фоне"), cx),
        Err(e) => window.push_notification(crate::i18n::say(&e), cx),
    };
    let note = if info.by_parent {
        tr("Не индексируется: исключена папка выше")
    } else if info.excluded {
        tr("Не индексируется")
    } else if info.exists {
        tr("Индексируется")
    } else {
        tr("Индекс FolderFox не построен")
    };
    let excluded = info.excluded;
    let (d1, d2) = (info.dir.clone(), info.dir);
    h_flex()
        .gap_2()
        .items_center()
        .child(div().w(crate::ui::s(130.)).flex_shrink_0().text_sm().text_color(muted).child(tr("Индекс FolderFox")))
        .child(div().flex_1().min_w_0().text_sm().child(note))
        .when(!info.by_parent, |d| {
            d.child(
                Button::new("props-index-exclude")
                    .small()
                    .label(if excluded { tr("Индексировать") } else { tr("Не индексировать") })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        report(crate::index::set_excluded(&d1, !excluded), window, cx);
                        this.refresh_index_info(d1.clone(), cx);
                    })),
            )
        })
        .when(!excluded && info.exists, |d| {
            d.child(Button::new("props-index-rescan").small().label(tr("Переиндексировать")).on_click(cx.listener(
                move |this, _, window, cx| {
                    report(crate::index::rescan(d2.clone()), window, cx);
                    this.refresh_index_info(d2.clone(), cx);
                },
            )))
        })
        .into_any_element()
}

/// "1234567" → "1 234 567".
fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// The Mark-of-the-Web alternate data stream of a file.
fn ads_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(":Zone.Identifier");
    PathBuf::from(name)
}

/// At most this many selected files are probed for MOTW streams.
const MAX_MOTW_CHECK: usize = 256;
/// At most this many MOTW-carrying files are offered for bulk unblock.
const MAX_MOTW_FILES: usize = 256;

/// Removes the `Zone.Identifier` stream of every path with `remove`; returns
/// the paths that were unblocked and the first error, if any.
fn unblock_paths(
    paths: &[PathBuf],
    remove: impl Fn(&Path) -> std::io::Result<()>,
) -> (Vec<PathBuf>, Option<String>) {
    let mut done = Vec::new();
    let mut first_err = None;
    for path in paths {
        match remove(&ads_path(path)) {
            Ok(()) => done.push(path.clone()),
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e.to_string());
                }
            }
        }
    }
    (done, first_err)
}

fn unblock_motw_paths(paths: &[PathBuf]) -> (Vec<PathBuf>, Option<String>) {
    unblock_paths(paths, |p| std::fs::remove_file(p))
}

/// The notice after unblocking: both the count that worked and the first error.
fn unblock_notice(done: usize, err: Option<&str>) -> Option<String> {
    match err {
        Some(e) if done == 0 => {
            Some(trf("Не удалось разблокировать файл: {}", &[&crate::i18n::say(e)]))
        }
        Some(e) => Some(trf(
            "Разблокировано файлов: {}. Ошибка: {}",
            &[&done, &crate::i18n::say(e)],
        )),
        None if done == 1 => Some(tr("Файл разблокирован").to_string()),
        None if done > 0 => Some(trf("Разблокировано файлов: {}", &[&done])),
        None => None,
    }
}

/// Rows of facts about `paths` (stat, link target, owner...), in display order.
fn read_facts(paths: &[PathBuf]) -> Facts {
    let mut f = Facts::default();
    let mut motw_checked = 0usize;
    if paths.len() > MAX_MOTW_CHECK {
        f.motw_truncated = true;
    }
    for p in paths {
        // Use symlink_metadata so directory symlinks are not walked or double-counted.
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.file_type().is_symlink() => {
                f.files = f.files.saturating_add(1);
            }
            Ok(m) if m.is_dir() => f.dirs.push(p.clone()),
            Ok(m) => {
                f.files = f.files.saturating_add(1);
                f.file_bytes = f.file_bytes.saturating_add(m.len());
                if m.is_file() {
                    if motw_checked >= MAX_MOTW_CHECK || f.motw_paths.len() >= MAX_MOTW_FILES {
                        f.motw_truncated = true;
                    } else {
                        motw_checked += 1;
                        if folderfox_archive::read_motw(p).is_some() {
                            f.motw_paths.push(p.clone());
                            if f.motw_paths.len() >= MAX_MOTW_FILES {
                                f.motw_truncated = true;
                            }
                        }
                    }
                }
            }
            Err(_) => {}
        }
    }
    let row = |l: &'static str, v: String| (tr(l).to_string(), v);
    if let [p] = paths {
        let lmeta = std::fs::symlink_metadata(p);
        let meta = std::fs::metadata(p);
        let is_link = lmeta.as_ref().is_ok_and(|m| m.file_type().is_symlink());
        let is_dir = meta.as_ref().is_ok_and(|m| m.is_dir());
        if !is_dir && !is_link && meta.as_ref().is_ok_and(|m| m.is_file()) {
            f.single_file = Some((p.clone(), meta.as_ref().map_or(0, |m| m.len())));
        }
        if !is_link && is_dir {
            f.index = Some(read_index_info(p));
        }
        f.rows.push(row("Имя", fs::display_name(p)));
        f.rows.push(row("Тип", type_text(p, is_dir, is_link)));
        f.rows.push(row("Расположение", p.parent().map(|d| d.display().to_string()).unwrap_or_default()));
        if is_link {
            let target = std::fs::read_link(p).map(|t| t.display().to_string()).unwrap_or_default();
            let target = if meta.is_err() { format!("{target} ({})", tr("не существует")) } else { target };
            f.rows.push(row("Ссылается на", target));
        }
        if let Ok(m) = &meta {
            on_disk_row(m, is_dir, &mut f.rows);
            f.rows.push(row("Изменён", fs::format_time(m.modified().ok())));
            if let Ok(t) = m.created() {
                f.rows.push(row("Создан", fs::format_time(Some(t))));
            }
            if let Ok(t) = m.accessed() {
                f.rows.push(row("Открывался", fs::format_time(Some(t))));
            }
        }
        if let Ok(m) = lmeta.as_ref().or(meta.as_ref()) {
            access_rows(m, &mut f.rows);
        }
        if !is_link && is_dir && let Ok(items) = fs::list_dir(p) {
            let hidden = items.iter().filter(|e| e.hidden).count();
            let links = items.iter().filter(|e| e.link).count();
            f.rows.push(row("Скрытых и ссылок", trf("скрытых: {}, ссылок: {}", &[&hidden, &links])));
        }
        if let Some(text) = git_of(p) {
            f.rows.push(row("Git", text));
        }
        #[cfg(target_os = "linux")]
        {
            if let Some(text) = mount_of(p) {
                f.rows.push(row("Файловая система", text));
            }
            if !is_dir {
                let lockers = crate::linux_ext::who_holds(p);
                if !lockers.is_empty() {
                    let list = lockers
                        .iter()
                        .map(|l| format!("{} (PID {})", l.name, l.pid))
                        .collect::<Vec<_>>()
                        .join(", ");
                    f.rows.push(row("Кто держит файл", list));
                }
            }
        }
        #[cfg(windows)]
        {
            if let Some(owner) = folderfox_win::win_extras::file_owner(p) {
                f.rows.push(row("Владелец", owner));
            }
            if !is_dir {
                if let Ok(lockers) = folderfox_win::lockers::who_holds(std::slice::from_ref(p))
                    && !lockers.is_empty()
                {
                    let list = lockers
                        .iter()
                        .map(|l| format!("{} (PID {})", l.name, l.pid))
                        .collect::<Vec<_>>()
                        .join(", ");
                    f.rows.push(row("Кто держит файл", list));
                }
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                if matches!(ext.as_str(), "exe" | "dll" | "msi" | "sys" | "ps1") {
                    let sig = tr(folderfox_win::win_extras::verify_authenticode(p)).to_string();
                    f.rows.push(row("Цифровая подпись", sig));
                }
            }
        }
    } else {
        let dirs = f.dirs.len();
        f.rows.push(row("Выделено", trf("Объектов: {} (файлов {}, папок {})", &[&paths.len(), &f.files, &dirs])));
        let parent = paths[0].parent();
        let same = paths.iter().all(|p| p.parent() == parent);
        let place = match parent {
            Some(d) if same => d.display().to_string(),
            _ => tr("разные папки").into(),
        };
        f.rows.push(row("Расположение", place));
    }
    let base = if paths.len() == 1 && f.dirs.len() == 1 {
        paths[0].clone()
    } else {
        paths[0].parent().map(Path::to_path_buf).unwrap_or_default()
    };
    if let Some((free, total)) = fs::space_of(&base) {
        f.rows.push(row("Диск", trf("свободно {} из {}", &[&fs::format_size(free), &fs::format_size(total)])));
    }
    f
}

fn type_text(p: &Path, is_dir: bool, is_link: bool) -> String {
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let entry = fs::Entry::new(name, is_dir, false, 0, None);
    #[allow(unused_mut)]
    let mut text = entry.type_label();
    #[cfg(not(windows))]
    if !is_dir {
        let mime = crate::apps::mime_of(p);
        if !mime.is_empty() {
            text.push_str(&format!(" ({mime})"));
        }
    }
    if is_link { trf("Ссылка: {}", &[&text]) } else { text }
}

/// Space taken on the disk by a file (sparse and compressed files differ).
#[cfg(unix)]
fn on_disk_row(m: &std::fs::Metadata, is_dir: bool, rows: &mut Vec<(String, String)>) {
    use std::os::unix::fs::MetadataExt;
    if !is_dir {
        rows.push((tr("На диске").to_string(), fs::format_size(m.blocks().saturating_mul(512))));
    }
}
#[cfg(not(unix))]
fn on_disk_row(_: &std::fs::Metadata, _: bool, _: &mut Vec<(String, String)>) {}

/// Unix: permissions and owner. Windows: attributes.
#[cfg(unix)]
fn access_rows(m: &std::fs::Metadata, rows: &mut Vec<(String, String)>) {
    use std::os::unix::fs::MetadataExt;
    rows.push((tr("Права").to_string(), mode_text(m.mode())));
    let user = name_of("/etc/passwd", m.uid()).unwrap_or_else(|| m.uid().to_string());
    let group = name_of("/etc/group", m.gid()).unwrap_or_else(|| m.gid().to_string());
    rows.push((tr("Владелец").to_string(), format!("{user} : {group}")));
    rows.push((tr("Inode").to_string(), trf("{}, жёстких ссылок: {}", &[&m.ino(), &m.nlink()])));
}

/// The mount holding `p` (longest mount point that is a prefix of it):
/// "ext4, /dev/nvme0n1p2 смонтирована в /".
#[cfg(target_os = "linux")]
fn mount_of(p: &Path) -> Option<String> {
    let real = std::fs::canonicalize(p).ok()?;
    let text = std::fs::read_to_string("/proc/mounts").ok()?;
    let unescape = |s: &str| s.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\");
    text.lines()
        .filter_map(|l| {
            let mut it = l.split(' ');
            let (dev, point, fstype) = (it.next()?, unescape(it.next()?), it.next()?);
            real.starts_with(&point).then(|| (point, dev.to_string(), fstype.to_string()))
        })
        .max_by_key(|(point, _, _)| point.len())
        .map(|(point, dev, fstype)| trf("{}, {} смонтирована в {}", &[&fstype, &dev, &point]))
}

/// "репозиторий /x/y, ветка main" when `p` is inside a git work tree.
fn git_of(p: &Path) -> Option<String> {
    let start = if p.is_dir() { p } else { p.parent()? };
    let root = start.ancestors().find(|d| d.join(".git").exists())?;
    let dot = root.join(".git");
    // A worktree or submodule has a ".git" file pointing at the real folder.
    let git_dir = if dot.is_file() {
        let text = std::fs::read_to_string(&dot).ok()?;
        let target = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
        if target.is_absolute() { target } else { root.join(target) }
    } else {
        dot
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let at = match head.trim().strip_prefix("ref: refs/heads/") {
        Some(branch) => trf("ветка {}", &[&branch]),
        None => trf("коммит {}", &[&head.trim().chars().take(10).collect::<String>()]),
    };
    Some(trf("репозиторий {}, {}", &[&root.display(), &at]))
}

#[cfg(windows)]
fn access_rows(m: &std::fs::Metadata, rows: &mut Vec<(String, String)>) {
    use std::os::windows::fs::MetadataExt;
    let a = m.file_attributes();
    let names = [
        (0x1, "только чтение"),
        (0x2, "скрытый"),
        (0x4, "системный"),
        (0x20, "архивный"),
        (0x800, "сжатый"),
        (0x4000, "зашифрованный"),
    ];
    let set: Vec<String> = names.iter().filter(|(bit, _)| a & bit != 0).map(|(_, n)| tr(n).to_string()).collect();
    if !set.is_empty() {
        rows.push((tr("Атрибуты").to_string(), set.join(", ")));
    }
}

/// "rwxr-xr-x (755)", with setuid/setgid/sticky.
#[cfg(unix)]
fn mode_text(mode: u32) -> String {
    let bit = |m: u32, c: char| if mode & m != 0 { c } else { '-' };
    let exec = |x: u32, special: u32, set: char, unset: char| match (mode & x != 0, mode & special != 0) {
        (true, true) => set,
        (false, true) => unset,
        (true, false) => 'x',
        (false, false) => '-',
    };
    let s: String = [
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        exec(0o100, 0o4000, 's', 'S'),
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        exec(0o010, 0o2000, 's', 'S'),
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        exec(0o001, 0o1000, 't', 'T'),
    ]
    .into_iter()
    .collect();
    format!("{s} ({:o})", mode & 0o7777)
}

/// Name for an id in /etc/passwd or /etc/group (`name:x:id:...`).
#[cfg(unix)]
fn name_of(file: &str, id: u32) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let id = id.to_string();
    text.lines().find_map(|l| {
        let mut parts = l.split(':');
        let name = parts.next()?;
        (parts.nth(1)? == id).then(|| name.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::{group_digits, read_facts};
    use crate::i18n::tr;

    #[test]
    fn groups_digits() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1234567), "1 234 567");
    }

    #[cfg(unix)]
    #[test]
    fn formats_modes() {
        use super::mode_text;
        assert_eq!(mode_text(0o755), "rwxr-xr-x (755)");
        assert_eq!(mode_text(0o4755), "rwsr-xr-x (4755)");
        assert_eq!(mode_text(0o1777), "rwxrwxrwt (1777)");
        assert_eq!(mode_text(0o644), "rw-r--r-- (644)");
    }

    #[test]
    fn finds_git_and_mount() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        if root.join(".git").exists() {
            let text = super::git_of(&root.join("src")).unwrap();
            assert!(text.contains(&root.display().to_string()), "{text}");
        }
        #[cfg(target_os = "linux")]
        assert!(super::mount_of(std::path::Path::new("/")).is_some());
    }

    #[test]
    fn bulk_unblock_removes_motw_streams_and_reports_first_error() {
        let dir = std::env::temp_dir().join(format!("folderfox-props-motw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let stream = super::ads_path(&a);
        std::fs::write(&stream, b"[ZoneTransfer]\nZoneId=3\n").unwrap();
        let (done, err) = super::unblock_paths(&[a.clone(), b.clone()], |p| std::fs::remove_file(p));
        assert_eq!(done, vec![a.clone()]);
        assert!(err.is_some(), "missing stream on b must be reported");
        assert!(!stream.exists());
        let (done2, err2) = super::unblock_paths(&[a.clone()], |p| std::fs::remove_file(p));
        assert!(done2.is_empty() && err2.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_facts_of_files_and_folders() {
        let dir = std::env::temp_dir().join(format!("folderfox-props-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "hello").unwrap();
        let f = read_facts(&[dir.join("a.txt"), dir.join("sub")]);
        assert_eq!((f.files, f.file_bytes, f.dirs.len()), (1, 5, 1));
        let f = read_facts(&[dir.join("a.txt")]);
        let name = tr("Имя").to_string();
        assert!(f.rows.iter().any(|(l, v)| *l == name && v == "a.txt"), "{:?}", f.rows);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_unblock_reports_count_and_first_error() {
        let notice = super::unblock_notice(2, Some("access denied")).unwrap();
        assert!(
            notice.contains('2') && notice.contains("access denied") && (notice.contains("Ошибка") || notice.contains("Error")),
            "{notice}"
        );
        assert!(super::unblock_notice(1, None).is_some());
        assert!(super::unblock_notice(0, Some("e")).is_some());
        assert!(super::unblock_notice(0, None).is_none());
    }

    #[test]
    fn motw_truncation_flag_for_many_paths() {
        let dir = std::env::temp_dir().join(format!("folderfox-props-many-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let limit = super::MAX_MOTW_CHECK;
        let paths: Vec<_> = (0..=limit)
            .map(|i| {
                let p = dir.join(format!("f{i}.bin"));
                std::fs::write(&p, b"x").unwrap();
                p
            })
            .collect();
        assert!(!read_facts(&paths[..limit]).motw_truncated);
        assert!(read_facts(&paths).motw_truncated);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
