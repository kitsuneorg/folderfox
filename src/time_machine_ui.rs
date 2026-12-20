//! Folder Time Machine: browse Windows VSS shadow copies of the current folder,
//! compare each snapshot with the live folder, and restore deleted or modified
//! files without ever overwriting an existing file.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::fs;
use crate::i18n::{tr, trf};
use crate::ui::{CenteredDialog as _, ResizableSpec};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TmDiffKind {
    Added,
    Removed,
    Modified,
    Same,
}

#[derive(Clone, Debug)]
struct TmEntry {
    is_dir: bool,
    size: u64,
    full_path: PathBuf,
}

#[derive(Clone, Debug)]
struct TmRow {
    name: String,
    kind: TmDiffKind,
    then: Option<TmEntry>,
    now: Option<TmEntry>,
}

#[derive(Clone, Debug)]
struct Moment {
    id: String,
    created_unix: Option<i64>,
    rows: Vec<TmRow>,
    changed: usize,
}

#[derive(Clone, Debug)]
struct HistoryRow {
    title: String,
    detail: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Removed,
    Modified,
    Added,
    Same,
}

impl Filter {
    const ALL: [Self; 5] = [Self::All, Self::Removed, Self::Modified, Self::Added, Self::Same];

    fn label(self) -> &'static str {
        match self {
            Self::All => "Все",
            Self::Removed => "Удалён из папки",
            Self::Modified => "Изменён",
            Self::Added => "Новый",
            Self::Same => "Без изменений",
        }
    }

    fn of(kind: TmDiffKind) -> Self {
        match kind {
            TmDiffKind::Added => Self::Added,
            TmDiffKind::Removed => Self::Removed,
            TmDiffKind::Modified => Self::Modified,
            TmDiffKind::Same => Self::Same,
        }
    }

    fn matches(self, kind: TmDiffKind) -> bool {
        match self {
            Self::All => true,
            Self::Removed => kind == TmDiffKind::Removed,
            Self::Modified => kind == TmDiffKind::Modified,
            Self::Added => kind == TmDiffKind::Added,
            Self::Same => kind == TmDiffKind::Same,
        }
    }
}

struct LoadResult {
    supported: bool,
    moments: Vec<Moment>,
}

fn load_moments(dir: &Path) -> LoadResult {
    #[cfg(windows)]
    {
        use folderfox_win::vss;
        let snapshots = vss::discover_snapshots(dir);
        let current = vss::read_folder_entries(dir);
        let moments = snapshots
            .into_iter()
            .map(|snap| {
                let rows: Vec<TmRow> = vss::diff_folder(&snap.entries, &current)
                    .into_iter()
                    .map(|row| TmRow {
                        name: row.name,
                        kind: match row.kind {
                            vss::DiffKind::Added => TmDiffKind::Added,
                            vss::DiffKind::Removed => TmDiffKind::Removed,
                            vss::DiffKind::Modified => TmDiffKind::Modified,
                            vss::DiffKind::Same => TmDiffKind::Same,
                        },
                        then: row.then.map(|e| TmEntry { is_dir: e.is_dir, size: e.size, full_path: e.full_path }),
                        now: row.now.map(|e| TmEntry { is_dir: e.is_dir, size: e.size, full_path: e.full_path }),
                    })
                    .collect();
                let changed = rows.iter().filter(|r| r.kind != TmDiffKind::Same).count();
                Moment { id: snap.id, created_unix: snap.created_unix, rows, changed }
            })
            .collect();
        LoadResult { supported: true, moments }
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        LoadResult { supported: false, moments: Vec::new() }
    }
}

fn restore_file(src: PathBuf, dest_dir: PathBuf, name: String) -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        folderfox_win::vss::restore_from_snapshot(&src, &dest_dir, &name)
    }
    #[cfg(not(windows))]
    {
        let _ = (src, dest_dir, name);
        Err("Восстановление из теневых копий доступно только в Windows".to_string())
    }
}

fn unix_to_system_time(secs: Option<i64>) -> Option<std::time::SystemTime> {
    let secs = secs?;
    if secs >= 0 {
        Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs as u64))
    } else {
        Some(std::time::UNIX_EPOCH - std::time::Duration::from_secs(secs.unsigned_abs()))
    }
}

fn explanation_text(supported: bool) -> &'static str {
    if supported {
        tr(
            "Теневые копии Windows не найдены. Включите «Защиту системы» для этого диска в Windows — точки восстановления создаются автоматически, и Folder Time Machine покажет их без прав администратора.",
        )
    } else {
        tr(
            "Folder Time Machine использует теневые копии Windows (VSS / «Защита системы»). На этой системе снимки недоступны; слева показана история операций FolderFox для этой папки.",
        )
    }
}

fn entry_paths(entry: &crate::history::UndoEntry) -> Vec<&Path> {
    use crate::history::UndoEntry as E;
    match entry {
        E::Rename { from, to } => vec![from.as_path(), to.as_path()],
        E::BatchRename(pairs) => pairs.iter().flat_map(|(a, b)| [a.as_path(), b.as_path()]).collect(),
        E::BatchRenameBack { pairs, current } => pairs
            .iter()
            .flat_map(|(a, b)| [a.as_path(), b.as_path()])
            .chain(current.iter().map(PathBuf::as_path))
            .collect(),
        E::NewFolder(path) => vec![path.as_path()],
        E::NewFile { path, .. } => vec![path.as_path()],
        E::Partial { reversible, .. } => reversible.as_deref().map(entry_paths).unwrap_or_default(),
        E::Move(pairs) => pairs.iter().flat_map(|(a, b)| [a.as_path(), b.as_path()]).collect(),
        E::MoveBack(items) => items.iter().flat_map(|(a, b, c)| [a.as_path(), b.as_path(), c.as_path()]).collect(),
        E::MoveMerge { moves, created_dirs, pruned_dirs } => moves
            .iter()
            .flat_map(|(a, b)| [a.as_path(), b.as_path()])
            .chain(created_dirs.iter().map(PathBuf::as_path))
            .chain(pruned_dirs.iter().map(PathBuf::as_path))
            .collect(),
        E::MoveMergeBack { moves, created_dirs, pruned_dirs } => moves
            .iter()
            .flat_map(|(a, b, c)| [a.as_path(), b.as_path(), c.as_path()])
            .chain(created_dirs.iter().map(PathBuf::as_path))
            .chain(pruned_dirs.iter().map(PathBuf::as_path))
            .collect(),
        E::Copy(created) => created.iter().map(PathBuf::as_path).collect(),
        E::CopyManifest { files, dirs } => {
            files.iter().map(|f| f.path.as_path()).chain(dirs.iter().map(PathBuf::as_path)).collect()
        }
        E::ArchiveRename { archive, .. } | E::ArchiveAdd { archive, .. } => vec![archive.as_path()],
    }
}

fn history_row(entry: &crate::history::UndoEntry, dir: &Path) -> Option<HistoryRow> {
    use crate::history::UndoEntry as E;
    let paths = entry_paths(entry);
    if !paths.iter().any(|p| crate::util::path_starts_with(p, dir)) {
        return None;
    }
    let display = |p: &Path| fs::display_name(p);
    let row = match entry {
        E::Rename { from, to } => HistoryRow {
            title: tr("Переименование").to_string(),
            detail: format!("{} → {}", display(from), display(to)),
        },
        E::BatchRename(pairs) | E::BatchRenameBack { pairs, .. } => HistoryRow {
            title: tr("Групповое переименование").to_string(),
            detail: trf("объектов: {}", &[&pairs.len()]),
        },
        E::NewFolder(path) => HistoryRow { title: tr("Новая папка").to_string(), detail: display(path) },
        E::NewFile { path, .. } => HistoryRow { title: tr("Новый файл").to_string(), detail: display(path) },
        E::Partial { replacements, .. } => {
            let replacements = *replacements;
            HistoryRow {
                title: tr("Частичная операция").to_string(),
                detail: trf("замен: {}", &[&replacements]),
            }
        }
        E::Move(pairs) => HistoryRow {
            title: tr("Перемещение").to_string(),
            detail: trf("объектов: {}", &[&pairs.len()]),
        },
        E::MoveBack(items) => HistoryRow {
            title: tr("Перемещение").to_string(),
            detail: trf("объектов: {}", &[&items.len()]),
        },
        E::MoveMerge { moves, .. } => HistoryRow {
            title: tr("Перемещение с объединением папок").to_string(),
            detail: trf("объектов: {}", &[&moves.len()]),
        },
        E::MoveMergeBack { moves, .. } => HistoryRow {
            title: tr("Перемещение с объединением папок").to_string(),
            detail: trf("объектов: {}", &[&moves.len()]),
        },
        E::Copy(created) => HistoryRow {
            title: tr("Копирование").to_string(),
            detail: trf("объектов: {}", &[&created.len()]),
        },
        E::CopyManifest { files, dirs } => HistoryRow {
            title: tr("Копирование").to_string(),
            detail: trf("объектов: {}", &[&(files.len() + dirs.len())]),
        },
        E::ArchiveRename { from, to, .. } => HistoryRow {
            title: tr("Переименование").to_string(),
            detail: format!("{from} → {to}"),
        },
        E::ArchiveAdd { entries, .. } => HistoryRow {
            title: tr("Копирование").to_string(),
            detail: trf("объектов: {}", &[&entries.len()]),
        },
    };
    Some(row)
}

fn history_rows(dir: &Path) -> Vec<HistoryRow> {
    let entries = crate::history::undo_snapshot();
    let mut rows = Vec::new();
    for entry in entries.iter().rev() {
        if let Some(row) = history_row(entry, dir) {
            rows.push(row);
            if rows.len() >= 10 {
                break;
            }
        }
    }
    rows
}

pub fn open(dir: PathBuf, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| TimeMachineView::new(dir, cx));
    window.open_resizable_centered(cx, ResizableSpec::design(920., 620., 640., 420.), move |dialog, _, _| {
        dialog
            .title(tr("Машина времени"))
            .on_ok(|_, _, _| false)
            .child(view.clone())
    });
}

pub struct TimeMachineView {
    dir: PathBuf,
    supported: bool,
    loading: bool,
    moments: Vec<Moment>,
    selected_id: Option<String>,
    filter: Filter,
    visible: Vec<usize>,
    restoring: bool,
    status: Option<String>,
    history: Vec<HistoryRow>,
    list_scroll: UniformListScrollHandle,
    load_gen: u64,
}

impl TimeMachineView {
    fn new(dir: PathBuf, cx: &mut Context<Self>) -> Self {
        let history = history_rows(&dir);
        let mut view = Self {
            dir,
            supported: cfg!(windows),
            loading: false,
            moments: Vec::new(),
            selected_id: None,
            filter: Filter::All,
            visible: Vec::new(),
            restoring: false,
            status: None,
            history,
            list_scroll: UniformListScrollHandle::new(),
            load_gen: 0,
        };
        view.reload(cx);
        view
    }

    fn selected_moment(&self) -> Option<&Moment> {
        let id = self.selected_id.as_deref()?;
        self.moments.iter().find(|m| m.id == id)
    }

    fn rebuild_visible(&mut self) {
        let visible: Vec<usize> = match self.selected_id.as_deref().and_then(|id| self.moments.iter().find(|m| m.id == id)) {
            Some(moment) => {
                let filter = self.filter;
                moment
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| filter.matches(row.kind))
                    .map(|(i, _)| i)
                    .collect()
            }
            None => Vec::new(),
        };
        self.visible = visible;
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_gen = self.load_gen.wrapping_add(1);
        let generation = self.load_gen;
        self.loading = true;
        self.history = history_rows(&self.dir);
        let dir = self.dir.clone();
        cx.spawn(async move |this, cx| {
            let res = cx.background_spawn(async move { load_moments(&dir) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.load_gen != generation {
                    return;
                }
                this.loading = false;
                this.supported = res.supported;
                this.moments = res.moments;
                let selected_still_exists = this
                    .selected_id
                    .as_ref()
                    .is_some_and(|id| this.moments.iter().any(|m| &m.id == id));
                if !selected_still_exists {
                    this.selected_id = this.moments.first().map(|m| m.id.clone());
                }
                this.rebuild_visible();
                cx.notify();
            });
        })
        .detach();
    }

    fn select_moment(&mut self, id: String, cx: &mut Context<Self>) {
        if self.selected_id.as_deref() == Some(id.as_str()) {
            return;
        }
        self.selected_id = Some(id);
        self.rebuild_visible();
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn start_restore(&mut self, src: PathBuf, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.restoring {
            return;
        }
        let dest = self.dir.clone();
        self.restoring = true;
        self.status = Some(trf("Восстанавливаю «{}»…", &[&name]));
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx.background_spawn(async move { restore_file(src, dest, name) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.restoring = false;
                match res {
                    Ok(path) => {
                        let restored_name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| fs::display_name(&path));
                        this.status = Some(trf("Восстановлено: {}", &[&restored_name]));
                        window.push_notification(trf("Восстановлен файл: {}", &[&restored_name]), cx);
                        this.reload(cx);
                    }
                    Err(e) => {
                        let msg = crate::i18n::say(&e);
                        this.status = Some(msg.clone());
                        window.push_notification(msg, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_rows(&mut self, range: std::ops::Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let (fg, muted, border, secondary, mono) = (
            theme.foreground,
            theme.muted_foreground,
            theme.border,
            theme.secondary,
            theme.mono_font_family.clone(),
        );
        let restoring = self.restoring;
        let mut out = Vec::new();
        let Some(moment) = self.selected_moment() else { return out };
        for vis_ix in range {
            let Some(&row_ix) = self.visible.get(vis_ix) else { continue };
            let Some(row) = moment.rows.get(row_ix) else { continue };
            let color = match row.kind {
                TmDiffKind::Removed => theme.danger,
                TmDiffKind::Modified => theme.warning,
                TmDiffKind::Added => theme.success,
                TmDiffKind::Same => muted,
            };
            let badge_bg = if row.kind == TmDiffKind::Same { secondary } else { color.opacity(0.14) };
            let is_dir = row.then.as_ref().or(row.now.as_ref()).is_some_and(|e| e.is_dir);
            let size_text = match (&row.then, &row.now) {
                (Some(a), Some(b)) if a.size != b.size => format!("{} → {}", fs::format_size(a.size), fs::format_size(b.size)),
                (_, Some(b)) => fs::format_size(b.size),
                (Some(a), None) => fs::format_size(a.size),
                _ => String::new(),
            };
            let can_restore = matches!(row.kind, TmDiffKind::Removed | TmDiffKind::Modified)
                && row.then.as_ref().is_some_and(|e| !e.is_dir);
            let restore_button = can_restore.then(|| {
                let Some(src) = row.then.as_ref().map(|e| e.full_path.clone()) else { unreachable!() };
                let name = row.name.clone();
                Button::new(("tm-restore", vis_ix))
                    .xsmall()
                    .when(row.kind == TmDiffKind::Removed, |b| b.primary())
                    .when(row.kind != TmDiffKind::Removed, |b| b.ghost())
                    .icon(Lucide::RotateCcw)
                    .disabled(restoring)
                    .label(tr("Восстановить"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_restore(src.clone(), name.clone(), window, cx);
                    }))
            });
            out.push(
                h_flex()
                    .w_full()
                    .h(crate::ui::s(42.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(border.opacity(0.5))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color)
                            .bg(badge_bg)
                            .child(tr(Filter::of(row.kind).label())),
                    )
                    .child(
                        Icon::new(if is_dir { Lucide::Folder } else { Lucide::File })
                            .size_3p5()
                            .text_color(muted)
                            .flex_shrink_0(),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(fg).child(row.name.clone()))
                    .when(!size_text.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .font_family(mono.clone())
                                .text_xs()
                                .text_color(muted)
                                .child(size_text),
                        )
                    })
                    .when_some(restore_button, |d, button| d.child(button))
                    .into_any_element(),
            );
        }
        out
    }
}

impl Render for TimeMachineView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (fg, muted, border, secondary, primary) = (
            theme.foreground,
            theme.muted_foreground,
            theme.border,
            theme.secondary,
            theme.primary,
        );

        let mut left = v_flex()
            .id("tm-left")
            .w(crate::ui::s(280.))
            .h_full()
            .flex_shrink_0()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(border)
            .pr_2()
            .gap_2();

        if self.moments.is_empty() {
            if self.loading {
                left = left.child(div().px_2().py_3().text_xs().text_color(muted).child(tr("Ищу теневые копии…")));
            } else {
                left = left.child(
                    v_flex()
                        .gap_1p5()
                        .p_2p5()
                        .rounded_md()
                        .bg(secondary.opacity(0.45))
                        .border_1()
                        .border_color(border)
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(Icon::new(Lucide::Info).size_3p5().text_color(primary))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(fg)
                                        .child(if self.supported {
                                            tr("Теневые копии Windows")
                                        } else {
                                            tr("Теневые копии недоступны")
                                        }),
                                ),
                        )
                        .child(div().text_xs().text_color(muted).child(explanation_text(self.supported))),
                );
            }
        } else {
            left = left.child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .px_1()
                    .child(Icon::new(Lucide::Clock).size_3p5().text_color(primary))
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(tr("Моменты времени"))),
            );
            for (ix, moment) in self.moments.iter().enumerate() {
                let selected = self.selected_id.as_deref() == Some(moment.id.as_str());
                let timestamp = fs::format_time_secs(unix_to_system_time(moment.created_unix));
                let id = moment.id.clone();
                let changed = moment.changed;
                left = left.child(
                    v_flex()
                        .id(("tm-moment", ix))
                        .flex_shrink_0()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(if selected { primary } else { border })
                        .when(selected, |d| d.bg(secondary))
                        .when(!selected, |d| d.hover(|d| d.bg(secondary.opacity(0.5))))
                        .cursor_pointer()
                        .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(fg).child(timestamp))
                        .child(
                            div()
                                .self_start()
                                .px_1p5()
                                .py_0p5()
                                .rounded_full()
                                .bg(primary.opacity(if selected { 0.2 } else { 0.1 }))
                                .text_xs()
                                .text_color(primary)
                                .child(trf("Изменений: {}", &[&changed])),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.select_moment(id.clone(), cx))),
                );
            }
        }

        left = left.child(
            h_flex()
                .gap_1p5()
                .items_center()
                .px_1()
                .pt_1()
                .child(Icon::new(Lucide::Undo2).size_3p5().text_color(muted))
                .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(tr("История FolderFox"))),
        );
        if self.history.is_empty() {
            left = left.child(
                div()
                    .px_1()
                    .pb_2()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("Недавних операций для этой папки нет")),
            );
        } else {
            for (ix, row) in self.history.iter().enumerate() {
                left = left.child(
                    v_flex()
                        .id(("tm-history", ix))
                        .gap_0p5()
                        .px_2()
                        .py_1p5()
                        .rounded_sm()
                        .bg(secondary.opacity(0.35))
                        .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(fg).child(row.title.clone()))
                        .child(div().text_xs().text_color(muted).truncate().child(row.detail.clone())),
                );
            }
            left = left.child(div().h(crate::ui::s(4.)));
        }

        let right: AnyElement = if let Some(moment) = self.selected_moment() {
            let timestamp = fs::format_time_secs(unix_to_system_time(moment.created_unix));
            let changed = moment.changed;
            let total = moment.rows.len();
            let filter = self.filter;
            let visible_count = self.visible.len();
            let status = self.status.clone();
            let body: AnyElement = if visible_count == 0 {
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("Нет файлов для выбранного фильтра"))
                    .into_any_element()
            } else {
                uniform_list("tm-diff-list", visible_count, cx.processor(Self::render_rows))
                    .track_scroll(&self.list_scroll)
                    .size_full()
                    .into_any_element()
            };
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .pl_3()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(fg).child(tr("Снимок")))
                        .child(div().text_xs().text_color(muted).child(timestamp))
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(trf("Изменений: {} из {}", &[&changed, &total])),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .children(Filter::ALL.into_iter().enumerate().map(|(ix, f)| {
                            let on = filter == f;
                            Button::new(("tm-filter", ix))
                                .xsmall()
                                .when(on, |b| b.primary())
                                .when(!on, |b| b.ghost())
                                .label(tr(f.label()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.filter = f;
                                    this.rebuild_visible();
                                    this.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
                                    cx.notify();
                                }))
                        }))
                        .when_some(status, |d, text| {
                            d.child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted).child(text))
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .rounded_md()
                        .border_1()
                        .border_color(border)
                        .overflow_hidden()
                        .child(body),
                )
                .into_any_element()
        } else if self.loading {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted)
                .child(tr("Ищу теневые копии…"))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .child(Icon::new(if self.supported { Lucide::Clock } else { Lucide::Info }).size_8().text_color(muted))
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(if self.supported {
                            tr("Снимков для сравнения нет")
                        } else {
                            tr("Теневые копии доступны только в Windows")
                        }),
                )
                .into_any_element()
        };

        let footer = crate::ui::dialog_footer_row(
            Some(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .child(
                        Button::new("tm-refresh")
                            .xsmall()
                            .ghost()
                            .icon(Lucide::RefreshCw)
                            .label(tr("Обновить"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reload(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(trf("Папка: {}", &[&self.dir.display()])),
                    )
                    .into_any_element(),
            ),
            [Button::new("tm-close")
                .label(tr("Закрыть"))
                .on_click(|_, window, cx| window.close_dialog(cx))
                .into_any_element()],
        );

        v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .gap_2()
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(left)
                    .child(right),
            )
            .child(footer)
    }
}
