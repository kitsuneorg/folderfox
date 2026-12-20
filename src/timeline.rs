//! The "Timeline" view of a pane: photos by the day they were taken, newest
//! first, in rows that keep the shape of every picture, with "N years ago" on
//! top and the years along the right edge. Photo folders of an Immich account
//! open this way by themselves; any folder with pictures can.
//!
//! Rows here have different heights, so this is not the `uniform_list` of the
//! other views: `Layout` holds the place of every cell, and only the visible
//! ones become elements. The scroll handle is the one of the list, so the
//! rubber band, autoscroll and the menu work the same.

use std::collections::HashMap;
use std::time::SystemTime;

use chrono::{DateTime, Datelike as _, Local, NaiveDate, NaiveDateTime};

use super::*;

/// Height of a row of photos (design px), and its limits under Ctrl+wheel.
const ROW_H: f32 = 200.;
const ROW_MIN: f32 = 90.;
const ROW_MAX: f32 = 480.;
const GAP: f32 = 4.;
const HEAD_H: f32 = 36.;
/// Space above the headings of the next days.
const DAY_GAP: f32 = 14.;
/// Space between two short days that share a row.
const SHARE_GAP: f32 = 28.;
/// Right strip with the years.
const SCRUB_W: f32 = 56.;
const MEMORY_W: f32 = 132.;
const MEMORY_H: f32 = 176.;

/// What is known about a file besides the listing.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Shot {
    /// Width by height.
    aspect: Option<f32>,
    taken: Option<NaiveDateTime>,
    secs: Option<u32>,
    /// The file itself was read, not only its thumbnail.
    read: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    Folders,
    Day(NaiveDate),
    Other,
}

#[derive(Clone, Copy, Debug)]
struct Item {
    row: usize,
    section: Section,
    aspect: f32,
}

#[derive(Clone, Copy, Debug)]
struct Cell {
    row: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

#[derive(Clone, Debug)]
struct Head {
    section: Section,
    x: f32,
    y: f32,
    w: f32,
    cells: Range<usize>,
}

#[derive(Default, Debug)]
struct Layout {
    cells: Vec<Cell>,
    heads: Vec<Head>,
    height: f32,
    /// Tallest cell: how far above the viewport a visible one can start.
    tallest: f32,
    /// Listing row → index in `cells`.
    of_row: HashMap<usize, usize>,
}

/// Sizes in real pixels.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Sizes {
    width: f32,
    row: f32,
    gap: f32,
    head: f32,
    day_gap: f32,
    share_gap: f32,
    top: f32,
}

/// Places `items` (already in order, sections together). Every full row is
/// stretched to the width; the last one of a day keeps its height. Days that
/// fill only a part of a row stand next to each other.
fn lay_out(items: &[Item], z: Sizes) -> Layout {
    let mut out = Layout { height: z.top, ..Default::default() };
    let width = z.width.max(1.);
    // The row shared by short days: where it starts and how much is taken.
    let mut shared: Option<(f32, f32)> = None;
    let mut i = 0;
    while i < items.len() {
        let section = items[i].section;
        let n = items[i..].iter().take_while(|it| it.section == section).count();
        let day = &items[i..i + n];
        i += n;
        let natural = day.iter().map(|it| it.aspect * z.row + z.gap).sum::<f32>() - z.gap;
        // A heading needs some room even over one narrow photo.
        let needs = natural.max(z.row * 0.9);
        let short = natural <= width;
        let (x0, y0) = match shared {
            Some((y, used)) if short && used + z.share_gap + needs <= width => (used + z.share_gap, y),
            _ => (0., if out.heads.is_empty() { out.height } else { out.height + z.day_gap }),
        };
        let first = out.cells.len();
        let (mut y, mut from) = (y0 + z.head, 0);
        while from < day.len() {
            let (mut sum, mut to) = (0., from);
            while to < day.len() {
                sum += day[to].aspect;
                to += 1;
                if sum * z.row + (to - from - 1) as f32 * z.gap >= width {
                    break;
                }
            }
            let gaps = (to - from - 1) as f32 * z.gap;
            let full = sum * z.row + gaps >= width;
            let h = if full { ((width - gaps) / sum).max(1.) } else { z.row };
            let mut x = x0;
            for it in &day[from..to] {
                let w = (it.aspect * h).min(width);
                out.of_row.insert(it.row, out.cells.len());
                out.cells.push(Cell { row: it.row, x, y, w, h });
                x += w + z.gap;
            }
            out.tallest = out.tallest.max(h);
            y += h + z.gap;
            from = to;
        }
        out.heads.push(Head { section, x: x0, y: y0, w: if short { needs } else { width }, cells: first..out.cells.len() });
        out.height = out.height.max(y - z.gap);
        shared = short.then_some((y0, x0 + needs));
    }
    out
}

impl Layout {
    /// Cells that can touch the band `top..bottom`.
    fn cells_in(&self, top: f32, bottom: f32) -> Range<usize> {
        let a = self.cells.partition_point(|c| c.y + self.tallest < top);
        let b = self.cells.partition_point(|c| c.y < bottom);
        a..b.max(a)
    }

    /// The cell above or below `at`, nearest to its middle.
    fn vertical(&self, at: usize, down: bool) -> Option<usize> {
        let me = self.cells.get(at)?;
        let mid = me.x + me.w / 2.;
        let next = if down {
            (at + 1..self.cells.len()).find(|&i| self.cells[i].y > me.y)
        } else {
            (0..at).rev().find(|&i| self.cells[i].y < me.y)
        }?;
        let y = self.cells[next].y;
        let same = |i: &usize| self.cells[*i].y == y;
        let away = |i: &usize| (self.cells[*i].x + self.cells[*i].w / 2. - mid).abs();
        let line: Vec<usize> = if down {
            (next..self.cells.len()).take_while(same).collect()
        } else {
            (0..=next).rev().take_while(same).collect()
        };
        line.into_iter().min_by(|a, b| away(a).total_cmp(&away(b)))
    }
}

/// What the items were made of: rows revision, number of rows, revision of
/// the sizes and dates.
type Source = (u64, usize, u64);

/// The state of the view in a pane.
pub(super) struct Timeline {
    row_h: f32,
    width: f32,
    items: Vec<Item>,
    items_of: Source,
    layout: std::rc::Rc<Layout>,
    laid: Option<(Source, Sizes)>,
    shots: HashMap<String, Shot>,
    shots_rev: u64,
    /// Same day in earlier years: the day and its first photo.
    memories: Vec<(NaiveDate, usize)>,
    dir: PathBuf,
    scan: Option<Task<()>>,
    pub(super) scrubbing: bool,
    /// Mouse over the years, from the top of the strip.
    scrub_at: Option<f32>,
    /// The view before this one took over a folder by itself.
    before: Option<Option<ViewMode>>,
    /// Chosen by hand for ordinary folders: comes back in every folder with
    /// pictures.
    kept: bool,
    /// Another view was chosen in a photo folder of an account.
    declined: bool,
}

impl Default for Timeline {
    fn default() -> Self {
        Timeline {
            row_h: ROW_H,
            width: 0.,
            items: Vec::new(),
            items_of: (0, 0, 0),
            layout: Default::default(),
            laid: None,
            shots: HashMap::new(),
            shots_rev: 0,
            memories: Vec::new(),
            dir: PathBuf::new(),
            scan: None,
            scrubbing: false,
            scrub_at: None,
            before: None,
            kept: false,
            declined: false,
        }
    }
}

fn is_media(e: &Entry) -> bool {
    !e.is_dir && matches!(fs::Category::of(e), fs::Category::Image | fs::Category::Video)
}

fn local(t: SystemTime) -> NaiveDateTime {
    DateTime::<Local>::from(t).naive_local()
}

/// "Сегодня", "Вчера", "Пятница", "Пн, 30 ноя", "Пн, 30 ноя 2025".
fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    let ago = (today - day).num_days();
    if ago == 0 {
        return tr("Сегодня").into();
    }
    if ago == 1 {
        return tr("Вчера").into();
    }
    let ru = crate::i18n::language() == 0;
    let code = match (ru, (2..7).contains(&ago), day.year() == today.year()) {
        (_, true, _) => "dddd",
        (true, _, true) => "ddd, d mmm",
        (true, ..) => "ddd, d mmm yyyy",
        (false, _, true) => "ddd, mmm d",
        (false, ..) => "ddd, mmm d, yyyy",
    };
    capital(&date_text(day, code))
}

fn date_text(day: NaiveDate, code: &str) -> String {
    use crate::viewers::numfmt::{Locale, format};
    let loc = if crate::i18n::language() == 0 { Locale::RU } else { Locale::EN };
    let days = NaiveDate::from_ymd_opt(1899, 12, 30).map_or(0, |start| (day - start).num_days());
    format(days as f64, code, false, loc)
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

fn years_ago(n: i32) -> String {
    let form = match (n % 10, n % 100) {
        (1, r) if r != 11 => tr("{} год назад"),
        (2..=4, r) if !(12..=14).contains(&r) => tr("{} года назад"),
        _ => tr("{} лет назад"),
    };
    form.replace("{}", &n.to_string())
}

fn duration_text(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// Keeps `labels` (position, number) at least `min` apart.
fn spread(labels: Vec<(f32, i32)>, min: f32) -> Vec<(f32, i32)> {
    let mut out: Vec<(f32, i32)> = Vec::new();
    for (y, n) in labels {
        if out.last().is_none_or(|(last, _)| y - last >= min) {
            out.push((y, n));
        }
    }
    out
}

impl FilePane {
    pub(super) fn in_timeline(&self) -> bool {
        self.special == Some(ViewMode::Timeline)
    }

    /// The view for the session file, with the row height.
    pub fn timeline_state(&self) -> String {
        format!("timeline:{}", self.timeline.row_h.round())
    }

    pub fn restore_timeline(&mut self, saved: &str, cx: &mut Context<Self>) {
        if let Some(h) = saved.strip_prefix("timeline:").and_then(|h| h.parse::<f32>().ok()) {
            self.timeline.row_h = h.clamp(ROW_MIN, ROW_MAX);
        }
        self.set_view_mode(ViewMode::Timeline, cx);
    }

    /// The user picked `mode`: remembers whether photo folders should go on
    /// opening as a timeline.
    pub(super) fn timeline_chosen(&mut self, mode: ViewMode) {
        let on = mode == ViewMode::Timeline;
        if crate::cloud_vfs::is_photo_folder(&self.path) {
            self.timeline.declined = !on;
        } else if on || self.in_timeline() {
            self.timeline.kept = on;
        }
        self.timeline.before = None;
    }

    /// After a folder was opened: photo folders of an account get the
    /// timeline, and folders without pictures the view used before.
    pub(super) fn adapt_timeline(&mut self, cx: &mut Context<Self>) {
        let want = if crate::cloud_vfs::is_photo_folder(&self.path) {
            crate::settings::General::get(cx).ui.feat_timeline && !self.timeline.declined
        } else {
            self.timeline.kept && !self.in_trash() && self.listing.entries.iter().any(|e| !e.hidden && is_media(e))
        };
        if want && !self.in_timeline() {
            self.timeline.before = Some(self.special);
            self.special = Some(ViewMode::Timeline);
        } else if !want && self.in_timeline() {
            self.special = self.timeline.before.take().flatten();
            if self.special == Some(ViewMode::Columns) && self.parents.is_none() {
                self.special = None;
            }
        }
    }

    /// Ctrl+wheel: taller or lower rows.
    pub(super) fn timeline_zoom(&mut self, notches: f32, cx: &mut Context<Self>) {
        self.timeline.row_h = (self.timeline.row_h * 1.12f32.powf(notches)).clamp(ROW_MIN, ROW_MAX);
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    fn shot_of(&self, e: &Entry) -> Shot {
        self.timeline.shots.get(e.key_ref().as_ref()).copied().unwrap_or_default()
    }

    /// Takes the sizes and dates the service sent with the listing, or starts
    /// reading them from the files in the background.
    fn gather_shots(&mut self, cx: &mut Context<Self>) {
        if self.timeline.dir != self.path {
            let t = &mut self.timeline;
            (t.dir, t.scan, t.laid) = (self.path.clone(), None, None);
            t.shots.clear();
            t.shots_rev += 1;
            let handle = self.scroll.0.borrow().base_handle.clone();
            handle.set_offset(point(px(0.), px(0.)));
        }
        if crate::cloud_vfs::is_cloud(&self.path) {
            let media = crate::cloud_vfs::media_of(&self.path);
            for e in self.listing.entries.iter().filter(|e| !e.is_dir) {
                let Some(m) = media.as_ref().and_then(|m| m.get(&e.name)) else { continue };
                let known = self.timeline.shots.entry(e.key()).or_default();
                known.aspect = m.aspect().or(known.aspect);
                known.taken = m.local_unix.and_then(|t| DateTime::from_timestamp(t, 0)).map(|t| t.naive_utc());
                known.secs = m.secs;
            }
            self.timeline.shots_rev += 1;
            return;
        }
        let todo: Vec<(String, PathBuf)> = self
            .listing
            .entries
            .iter()
            .filter(|e| !e.is_dir && fs::Category::of(e) == fs::Category::Image)
            .filter(|e| !self.timeline.shots.get(e.key_ref().as_ref()).is_some_and(|s| s.read))
            .map(|e| (e.key(), self.entry_path(e)))
            .collect();
        if todo.is_empty() {
            return;
        }
        let dir = self.path.clone();
        self.timeline.scan = Some(cx.spawn(async move |this, cx| {
            // The first answer soon, then fewer and larger ones: every answer
            // moves the pictures.
            let mut rest = todo.as_slice();
            let mut take = 64;
            while !rest.is_empty() {
                let (now, later) = rest.split_at(take.min(rest.len()));
                (rest, take) = (later, (take * 4).min(4096));
                let now = now.to_vec();
                let found = cx
                    .background_spawn(async move {
                        now.into_iter()
                            .map(|(key, path)| {
                                let (aspect, taken) = crate::viewers::raw::photo_facts(&path);
                                (key, Shot { aspect, taken, secs: None, read: true })
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                let alive = this.update(cx, |p, cx| {
                    if p.timeline.dir != dir {
                        return false;
                    }
                    p.timeline.shots.extend(found);
                    p.timeline.shots_rev += 1;
                    cx.notify();
                    true
                });
                if !matches!(alive, Ok(true)) {
                    return;
                }
            }
        }));
    }

    fn rebuild_items(&mut self) {
        let mut dated: Vec<((u8, i64), Item)> = Vec::with_capacity(self.listing.rows.len());
        for row in 0..self.listing.rows.len() {
            let Some(e) = self.listing.entry(row) else { continue };
            let shot = self.shot_of(e);
            let taken = shot.taken.or_else(|| e.modified.map(local));
            // Folders, then the days from the newest, then everything else.
            let (order, section, aspect) = match taken {
                _ if e.is_dir => ((0, 0), Section::Folders, 0.8),
                Some(t) if is_media(e) => {
                    let plain = if fs::Category::of(e) == fs::Category::Video { 16. / 9. } else { 4. / 3. };
                    let aspect = shot.aspect.unwrap_or(plain).clamp(0.35, 4.);
                    ((1, -t.and_utc().timestamp()), Section::Day(t.date()), aspect)
                }
                _ => ((2, 0), Section::Other, 0.8),
            };
            dated.push((order, Item { row, section, aspect }));
        }
        dated.sort_by_key(|(order, _)| *order);
        self.timeline.items = dated.into_iter().map(|(_, it)| it).collect();

        let today = Local::now().date_naive();
        self.timeline.memories.clear();
        if crate::cloud_vfs::is_cloud(&self.path) && !crate::cloud_vfs::is_photo_feed(&self.path) {
            return;
        }
        for it in &self.timeline.items {
            if let Section::Day(d) = it.section
                && d.year() < today.year()
                && (d.month(), d.day()) == (today.month(), today.day())
                && self.timeline.memories.last().is_none_or(|(last, _)| *last != d)
            {
                self.timeline.memories.push((d, it.row));
            }
        }
    }

    /// Brings the layout up to date. The photo at the top stays where it is
    /// when sizes become known or the window changes.
    pub(super) fn lay_timeline(&mut self, cx: &mut Context<Self>) {
        let rows = (self.rows_rev, self.listing.rows.len());
        if self.timeline.dir != self.path || (self.timeline.items_of.0, self.timeline.items_of.1) != rows {
            self.gather_shots(cx);
        }
        let source = (rows.0, rows.1, self.timeline.shots_rev);
        if self.timeline.items_of != source || self.timeline.laid.is_none() {
            self.rebuild_items();
            self.timeline.items_of = source;
        }
        let sf = crate::ui::sf;
        let t = &self.timeline;
        let sizes = Sizes {
            width: (if t.width > 0. { t.width } else { 900. }) - sf(SCRUB_W) - sf(12.),
            row: sf(t.row_h),
            gap: sf(GAP),
            head: sf(HEAD_H),
            day_gap: sf(DAY_GAP),
            share_gap: sf(SHARE_GAP),
            top: if t.memories.is_empty() { 0. } else { sf(MEMORY_H + 24.) },
        };
        if t.laid == Some((source, sizes)) {
            return;
        }
        let handle = self.scroll.0.borrow().base_handle.clone();
        let top = -f32::from(handle.offset().y);
        let same_rows = t.laid.is_some_and(|((rev, n, _), _)| (rev, n) == rows);
        let hold = t.layout.cells_in(top, f32::MAX).find_map(|i| {
            let c = t.layout.cells.get(i)?;
            (c.y + c.h >= top).then_some((c.row, c.y - top))
        });
        let new = lay_out(&t.items, sizes);
        if same_rows
            && top > 1.
            && let Some((row, dy)) = hold
            && let Some(c) = new.of_row.get(&row).and_then(|&i| new.cells.get(i))
        {
            handle.set_offset(point(px(0.), px(-(c.y - dy).max(0.))));
        }
        self.timeline.layout = std::rc::Rc::new(new);
        self.timeline.laid = Some((source, sizes));
    }

    /// The listing rows from `a` to `b` in the order of this view.
    pub(super) fn timeline_between(&self, a: usize, b: usize) -> Vec<usize> {
        let l = &self.timeline.layout;
        match (l.of_row.get(&a), l.of_row.get(&b)) {
            (Some(&a), Some(&b)) => l.cells[a.min(b)..=a.max(b)].iter().map(|c| c.row).collect(),
            _ => vec![b],
        }
    }

    /// The row a key moves the cursor to.
    pub(super) fn timeline_target(&self, m: Move, from: Option<usize>) -> usize {
        let l = &self.timeline.layout;
        let Some(last) = l.cells.len().checked_sub(1) else { return 0 };
        let at = from.and_then(|r| l.of_row.get(&r).copied());
        let target = match (m, at) {
            (Move::Last, _) => last,
            (Move::First, _) | (_, None) => 0,
            (Move::Left, Some(i)) => i.saturating_sub(1),
            (Move::Right, Some(i)) => i + 1,
            (Move::Prev, Some(i)) => l.vertical(i, false).unwrap_or(i),
            (Move::Next, Some(i)) => l.vertical(i, true).unwrap_or(i),
            (Move::PageUp, Some(i)) => self.timeline_page(i, false),
            (Move::PageDown, Some(i)) => self.timeline_page(i, true),
        };
        // The layout may be a frame older than the rows.
        l.cells[target.min(last)].row.min(self.listing.rows.len().saturating_sub(1))
    }

    fn timeline_page(&self, from: usize, down: bool) -> usize {
        let l = &self.timeline.layout;
        let page = f32::from(self.list_geometry().0.size.height) * 0.9;
        let mut at = from;
        while (l.cells[at].y - l.cells[from].y).abs() < page {
            let Some(next) = l.vertical(at, down) else { break };
            at = next;
        }
        at
    }

    pub(super) fn timeline_reveal(&mut self, row: usize, cx: &mut Context<Self>) {
        self.lay_timeline(cx);
        let l = self.timeline.layout.clone();
        let Some(c) = l.of_row.get(&row).and_then(|&i| l.cells.get(i)) else { return };
        let (bounds, off) = self.list_geometry();
        let (top, height) = (-f32::from(off.y), f32::from(bounds.size.height));
        let head = crate::ui::sf(HEAD_H);
        if c.y - head < top {
            self.timeline_scroll_to(c.y - head);
        } else if c.y + c.h > top + height {
            self.timeline_scroll_to(c.y + c.h - height + crate::ui::sf(8.));
        }
    }

    fn timeline_scroll_to(&self, y: f32) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let max = (self.timeline.layout.height + crate::ui::sf(24.) - f32::from(handle.bounds().size.height)).max(0.);
        handle.set_offset(point(px(0.), px(-y.clamp(0., max))));
    }

    /// Rows under the rubber band (content coordinates).
    pub(super) fn timeline_band(&self, x: (f32, f32), y: (f32, f32)) -> Vec<usize> {
        let l = &self.timeline.layout;
        l.cells[l.cells_in(y.0, y.1)]
            .iter()
            .filter(|c| c.y + c.h >= y.0 && c.x <= x.1 && c.x + c.w >= x.0)
            .map(|c| c.row)
            .collect()
    }

    /// The middle of the cell of `row`, for a menu opened by key.
    pub(super) fn timeline_spot(&self, row: usize) -> Option<(f32, f32)> {
        let l = &self.timeline.layout;
        l.of_row.get(&row).and_then(|&i| l.cells.get(i)).map(|c| (c.x + c.w / 2., c.y + c.h / 2.))
    }

    /// Follows the mouse on the strip of years; scrolls while it is pressed.
    pub(super) fn scrub_to(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let (b, _) = self.list_geometry();
        let height = f32::from(b.size.height).max(1.);
        let at = f32::from(pos.y - b.origin.y).clamp(0., height);
        self.timeline.scrub_at = Some(at);
        if self.timeline.scrubbing {
            self.timeline_scroll_to(at / height * self.timeline.layout.height - height / 2.);
        }
        cx.notify();
    }

    pub(super) fn end_scrub(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.timeline.scrubbing) {
            self.timeline.scrub_at = None;
            cx.notify();
        }
    }

    /// A click on a heading selects its day, or takes it out again.
    fn toggle_day(&mut self, cells: Range<usize>, cx: &mut Context<Self>) {
        let l = self.timeline.layout.clone();
        let Some(cells) = l.cells.get(cells) else { return };
        let keys: Vec<String> = cells
            .iter()
            .filter_map(|c| self.listing.entry(c.row))
            .filter(|e| !is_parent_entry(e))
            .map(|e| e.key())
            .collect();
        if keys.iter().all(|k| self.selected.contains(k)) {
            for k in &keys {
                self.selected.remove(k);
            }
        } else {
            self.selected.extend(keys);
        }
        self.refresh_sel_stats();
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    /// The scrolled area with the visible photos, and the years.
    pub(super) fn render_timeline(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.lay_timeline(cx);
        let l = self.timeline.layout.clone();
        let handle = self.scroll.0.borrow().base_handle.clone();
        let height = f32::from(handle.bounds().size.height);
        let height = if height > 0. { height } else { f32::from(window.viewport_size().height) };
        let top = -f32::from(handle.offset().y);
        // A little more than the window shows, so scrolling meets ready pictures.
        let (from, to) = (top - height * 0.3, top + height * 1.3);
        let focused = self.focus_handle.is_focused(window);
        let selection = self.selected_paths_arc();

        let mut learned = false;
        let mut cells: Vec<AnyElement> = Vec::new();
        for c in &l.cells[l.cells_in(from, to)] {
            let Some(e) = self.listing.entry(c.row).cloned() else { continue };
            let thumb = self.thumb(&e, cx);
            // The shape of a file nothing else told about.
            if let Some(image) = &thumb
                && is_media(&e)
                && self.shot_of(&e).aspect.is_none()
            {
                let size = image.size(0);
                let (w, h) = (size.width.0 as f32, size.height.0 as f32);
                if w > 0. && h > 0. {
                    self.timeline.shots.entry(e.key()).or_default().aspect = Some(w / h);
                    learned = true;
                }
            }
            cells.push(self.timeline_cell(*c, &e, thumb, focused, &selection, cx));
        }
        if learned {
            self.timeline.shots_rev += 1;
            cx.notify();
        }
        let today = Local::now().date_naive();
        let ends = |h: &Head| l.cells.get(h.cells.end.saturating_sub(1)).map_or(0., |c| c.y + c.h);
        let first = l.heads.partition_point(|h| ends(h) < from);
        let heads: Vec<AnyElement> = l.heads[first..]
            .iter()
            .enumerate()
            .take_while(|(_, h)| h.y < to)
            .map(|(i, h)| self.timeline_head(first + i, h, today, cx))
            .collect();
        let memories = (!self.timeline.memories.is_empty() && from < crate::ui::sf(MEMORY_H))
            .then(|| self.render_memories(today, cx));
        let pane = cx.entity().downgrade();
        let known = self.timeline.width;
        let content = div()
            .relative()
            .w_full()
            .h(px(l.height + crate::ui::sf(24.)))
            .children(memories)
            .children(heads)
            .children(cells);
        let area = div()
            .id("timeline")
            .size_full()
            .pl(crate::ui::s(4.))
            .overflow_y_scroll()
            .track_scroll(&handle)
            .child(content);
        // The width is known only once laid out; a change lays the photos anew.
        let measure = canvas(
            move |b, _, cx| {
                let width = f32::from(b.size.width);
                if (width - known).abs() > 0.5 {
                    let _ = pane.update(cx, |p, cx| {
                        p.timeline.width = width;
                        cx.notify();
                    });
                }
            },
            |_, _, _, _| {},
        );
        div()
            .relative()
            .size_full()
            .child(measure.absolute().size_full())
            .child(self.smooth.layer(&handle))
            .child(empty_area(area, cx))
            .child(self.render_years(height, top, cx))
            .into_any_element()
    }

    fn timeline_cell(
        &self,
        c: Cell,
        e: &Entry,
        thumb: Option<Arc<RenderImage>>,
        focused: bool,
        selection: &Arc<[PathBuf]>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (fill, primary, muted, on_primary) =
            (theme.muted, theme.primary, theme.muted_foreground, theme.primary_foreground);
        let (drop_bg, cursor_color) = (theme.drag_border, theme.ring);
        let row = c.row;
        let selected = self.selected.contains(e.key_ref().as_ref());
        let is_cursor = focused && self.cursor_shown && self.cursor == Some(row) && !selected;
        let secs = self.shot_of(e).secs.filter(|s| *s > 0);
        let video = fs::Category::of(e) == fs::Category::Video && (thumb.is_some() || secs.is_some());
        let inset = if selected { crate::ui::s(6.) } else { px(0.) };
        let group: SharedString = format!("shot-{row}").into();
        let round = crate::ui::s(4.);

        let face = div().relative().size_full().rounded(round).overflow_hidden().bg(fill);
        let face = match thumb {
            Some(image) => face.child(img(image).size_full().rounded(round).object_fit(ObjectFit::Cover)),
            None => {
                let icon = icons::icon_sized(
                    icons::key_for(e.dir().unwrap_or(&self.path), e),
                    if e.is_dir { IconName::Folder } else { IconName::File },
                    if e.is_dir { primary } else { muted },
                    px((c.h * 0.32).min(crate::ui::sf(56.))),
                    cx,
                );
                face.flex().flex_col().items_center().justify_center().gap_1().child(icon).when(!is_media(e), |d| {
                    let name = div().w_full().px_2().text_center().truncate();
                    d.child(name.text_size(crate::ui::s(LIST_SMALL)).child(e.name.clone()))
                })
            }
        };
        // The length of a video, or just its sign while that is unknown.
        let badge = video.then(|| {
            h_flex()
                .absolute()
                .top(crate::ui::s(6.))
                .right(crate::ui::s(6.))
                .px(crate::ui::s(6.))
                .py(crate::ui::s(2.))
                .gap_1()
                .rounded(round)
                .bg(black().opacity(0.55))
                .text_size(crate::ui::s(LIST_SMALL))
                .text_color(white())
                .children(secs.map(duration_text))
                .child(Icon::new(IconName::Play).size(crate::ui::s(11.)).text_color(white()))
        });
        let tick = div()
            .id(("shot-tick", row))
            .absolute()
            .top(crate::ui::s(6.))
            .left(crate::ui::s(6.))
            .size(crate::ui::s(20.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .map(|d| {
                if selected {
                    let check = Icon::new(IconName::Check).size(crate::ui::s(13.)).text_color(on_primary);
                    d.bg(primary).border_color(primary).child(check)
                } else {
                    d.bg(black().opacity(0.3))
                        .border_color(white().opacity(0.9))
                        .invisible()
                        .group_hover(group.clone(), |s| s.visible())
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.focus(window, cx);
                    this.toggle_row(row, cx);
                }),
            );
        let el = div()
            .id(("shot", row))
            .group(group)
            .absolute()
            .left(px(c.x))
            .top(px(c.y))
            .w(px(c.w))
            .h(px(c.h))
            .p(inset)
            .rounded(round)
            .when(selected, |d| d.bg(primary.opacity(0.22)))
            .when(e.hidden, |d| d.opacity(0.55))
            .when(self.is_cut(e, cx), |d| d.opacity(0.45))
            .child(face)
            .when(is_cursor, |d| {
                d.child(div().absolute().inset_0().rounded(round).border_2().border_color(cursor_color))
            })
            .children(badge)
            .child(tick);
        self.item_handlers(el, row, e, selected, selection, drop_bg, true, cx).into_any_element()
    }

    fn timeline_head(&self, i: usize, h: &Head, today: NaiveDate, cx: &mut Context<Self>) -> AnyElement {
        let label = match h.section {
            Section::Folders => tr("Папки").to_string(),
            Section::Other => tr("Остальные файлы").to_string(),
            Section::Day(d) => day_label(d, today),
        };
        let cells = h.cells.clone();
        let count = (h.cells.len() > 1).then(|| {
            div()
                .text_size(crate::ui::s(LIST_SMALL))
                .font_weight(FontWeight::NORMAL)
                .text_color(cx.theme().muted_foreground)
                .child(h.cells.len().to_string())
        });
        let title = h_flex()
            .id(("day", i))
            .max_w_full()
            .gap_2()
            .cursor_pointer()
            .text_size(crate::ui::s(15.))
            .font_weight(FontWeight::MEDIUM)
            .child(div().truncate().child(label))
            .children(count)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.focus(window, cx);
                    this.toggle_day(cells.clone(), cx);
                }),
            );
        h_flex()
            .absolute()
            .left(px(h.x))
            .top(px(h.y))
            .w(px(h.w))
            .h(crate::ui::s(HEAD_H))
            .child(title)
            .into_any_element()
    }

    /// The same day in earlier years; a click scrolls to it.
    fn render_memories(&mut self, today: NaiveDate, cx: &mut Context<Self>) -> AnyElement {
        let fill = cx.theme().muted;
        let round = crate::ui::s(8.);
        let mut cards: Vec<AnyElement> = Vec::new();
        for (i, (day, row)) in self.timeline.memories.clone().into_iter().enumerate() {
            let Some(e) = self.listing.entry(row).cloned() else { continue };
            let thumb = self.thumb(&e, cx);
            let shade = linear_gradient(
                0.,
                linear_color_stop(black().opacity(0.7), 0.),
                linear_color_stop(black().opacity(0.), 1.),
            );
            let caption = div()
                .absolute()
                .bottom_0()
                .left_0()
                .w_full()
                .px_2()
                .pt(crate::ui::s(28.))
                .pb_2()
                .rounded_b(round)
                .bg(shade)
                .text_size(crate::ui::s(14.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(white())
                .child(years_ago(today.year() - day.year()));
            let card = div()
                .id(("memory", i))
                .relative()
                .w(crate::ui::s(MEMORY_W))
                .h(crate::ui::s(MEMORY_H))
                .flex_shrink_0()
                .rounded(round)
                .overflow_hidden()
                .bg(fill)
                .cursor_pointer()
                .children(thumb.map(|t| img(t).size_full().rounded(round).object_fit(ObjectFit::Cover)))
                .child(caption)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    let l = this.timeline.layout.clone();
                    if let Some(h) = l.heads.iter().find(|h| h.section == Section::Day(day)) {
                        this.timeline_scroll_to(h.y);
                        cx.notify();
                    }
                }));
            cards.push(card.into_any_element());
        }
        h_flex()
            .id("memories")
            .absolute()
            .top(crate::ui::s(8.))
            .left_0()
            .w_full()
            .pr(crate::ui::s(SCRUB_W))
            .gap_2()
            .overflow_x_scroll()
            .children(cards)
            .into_any_element()
    }

    /// Years along the right edge, in place of a scrollbar.
    fn render_years(&self, height: f32, top: f32, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, fg, primary) = (theme.muted_foreground, theme.foreground, theme.primary);
        let (popover, border) = (theme.popover, theme.border);
        let sf = crate::ui::sf;
        let l = &self.timeline.layout;
        let total = l.height.max(1.);
        if total <= height {
            return div().into_any_element();
        }
        let place = |y: f32| y / total * height;
        let days: Vec<(f32, NaiveDate)> = l
            .heads
            .iter()
            .filter_map(|h| if let Section::Day(d) = h.section { Some((h.y, d)) } else { None })
            .collect();

        let (mut years, mut months) = (Vec::new(), Vec::new());
        let mut last: Option<NaiveDate> = None;
        for (y, d) in &days {
            if last.is_none_or(|l| l.year() != d.year()) {
                years.push((place(*y), d.year()));
            } else if last.is_none_or(|l| l.month() != d.month()) {
                months.push((place(*y), 0));
            }
            last = Some(*d);
        }
        let years = spread(years, sf(18.));
        // A dot per month, where no year is written.
        let free = |y: f32| years.iter().all(|(yy, _)| y - yy > sf(18.) || yy - y > sf(3.));
        let dots: Vec<AnyElement> = spread(months, sf(6.))
            .into_iter()
            .filter(|(y, _)| free(*y))
            .map(|(y, _)| {
                let dot = div().absolute().right(crate::ui::s(10.)).top(px(y + sf(4.)));
                dot.size(crate::ui::s(3.)).rounded_full().bg(muted.opacity(0.6)).into_any_element()
            })
            .collect();
        let names: Vec<AnyElement> = years
            .iter()
            .map(|(y, year)| {
                let name = div().absolute().right(crate::ui::s(8.)).top(px(y.min(height - sf(16.))));
                name.text_size(crate::ui::s(LIST_SMALL)).text_color(muted).child(year.to_string()).into_any_element()
            })
            .collect();

        let bubble = self.timeline.scrub_at.and_then(|at| {
            let y = at / height * total;
            let idx = days.partition_point(|(head, _)| *head <= y);
            let (_, day) = days.get(idx.saturating_sub(1)).or(days.first())?;
            let text = capital(&date_text(*day, "mmmm yyyy"));
            Some(
                div()
                    .absolute()
                    .right(crate::ui::s(SCRUB_W - 8.))
                    .top(px((at - sf(14.)).clamp(0., (height - sf(28.)).max(0.))))
                    .px_2()
                    .py_1()
                    .whitespace_nowrap()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(popover)
                    .text_size(crate::ui::s(LIST_SMALL))
                    .text_color(fg)
                    .child(text),
            )
        });
        let mark = place(top.max(0.) + height / 2.).clamp(0., (height - sf(2.)).max(0.));
        let mark = div().absolute().right_0().top(px(mark)).w(crate::ui::s(36.)).h(crate::ui::s(2.));
        div()
            .id("years")
            .absolute()
            .top_0()
            .right_0()
            .h_full()
            .w(crate::ui::s(SCRUB_W))
            .cursor_pointer()
            .children(dots)
            .children(names)
            .child(mark.rounded_full().bg(primary))
            .children(bubble)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.focus(window, cx);
                    this.timeline.scrubbing = true;
                    this.scrub_to(ev.position, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.band.is_none() && !this.timeline.scrubbing {
                    this.scrub_to(ev.position, cx);
                }
            }))
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                if !*over && !this.timeline.scrubbing {
                    this.timeline.scrub_at = None;
                    cx.notify();
                }
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Item, Layout, Section, Sizes, day_label, duration_text, lay_out, spread, years_ago};
    use chrono::{Days, NaiveDate};

    const Z: Sizes = Sizes { width: 1000., row: 200., gap: 4., head: 36., day_gap: 14., share_gap: 28., top: 0. };

    fn day(n: u64) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 10).unwrap() - Days::new(n)
    }

    fn items(days: &[&[f32]]) -> Vec<Item> {
        let mut out = Vec::new();
        for (n, aspects) in days.iter().enumerate() {
            for a in *aspects {
                out.push(Item { row: out.len(), section: Section::Day(day(n as u64)), aspect: *a });
            }
        }
        out
    }

    fn right(l: &Layout, y: f32) -> f32 {
        l.cells.iter().filter(|c| c.y == y).map(|c| c.x + c.w).fold(0., f32::max)
    }

    #[test]
    fn full_rows_reach_the_edge_and_keep_the_shape() {
        let l = lay_out(&items(&[&[1.5; 9]]), Z);
        assert!((right(&l, l.cells[0].y) - 1000.).abs() < 0.1);
        for c in &l.cells {
            assert!((c.w / c.h - 1.5).abs() < 0.01);
        }
        // The rest of the day is not blown up to the width.
        assert_eq!(l.cells.last().unwrap().h, 200.);
        assert_eq!(l.heads.len(), 1);
    }

    #[test]
    fn a_panorama_fits_the_width() {
        let l = lay_out(&items(&[&[4.]]), Sizes { width: 300., ..Z });
        assert!(l.cells[0].w <= 300.1 && l.cells[0].h < 200.);
    }

    #[test]
    fn short_days_share_a_row() {
        let l = lay_out(&items(&[&[1.], &[1., 1.], &[1.5; 9], &[1.]]), Z);
        assert_eq!(l.heads[0].y, l.heads[1].y);
        assert!(l.heads[1].x > l.heads[0].x + 200.);
        // A long day starts its own row, and so does the one after it.
        assert!(l.heads[2].y > l.heads[1].y && l.heads[2].x == 0.);
        assert!(l.heads[3].y > l.cells[l.heads[2].cells.end - 1].y && l.heads[3].x == 0.);
        for (i, a) in l.cells.iter().enumerate() {
            for b in &l.cells[i + 1..] {
                let beside = a.x + a.w <= b.x + 0.1 || b.x + b.w <= a.x + 0.1;
                let stacked = a.y + a.h <= b.y + 0.1 || b.y + b.h <= a.y + 0.1;
                assert!(beside || stacked, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn keys_move_between_rows() {
        let l = lay_out(&items(&[&[1.; 9], &[1.; 2]]), Z);
        let below = l.vertical(1, true).unwrap();
        assert!(l.cells[below].y > l.cells[1].y && (l.cells[below].x - l.cells[1].x).abs() < 120.);
        assert_eq!(l.vertical(below, false), Some(1));
        assert_eq!(l.vertical(0, false), None);
        assert_eq!(l.vertical(l.cells.len() - 1, true), None);
        assert_eq!(l.cells_in(0., 10_000.), 0..11);
        assert!(l.cells_in(0., 1.).is_empty());
    }

    #[test]
    fn labels() {
        assert_eq!(day_label(day(0), day(0)), "Сегодня");
        assert_eq!(day_label(day(1), day(0)), "Вчера");
        assert_eq!(day_label(day(6), day(0)), "Пятница");
        assert_eq!(day_label(day(10), day(0)), "Пн, 30 ноя");
        assert_eq!(day_label(NaiveDate::from_ymd_opt(2025, 1, 5).unwrap(), day(0)), "Вс, 5 янв 2025");
        let ago: Vec<String> = [1, 3, 11, 21].into_iter().map(years_ago).collect();
        assert_eq!(ago, ["1 год назад", "3 года назад", "11 лет назад", "21 год назад"]);
        assert_eq!([duration_text(34), duration_text(3661)], ["0:34", "1:01:01"]);
        assert_eq!(spread(vec![(0., 1), (5., 2), (20., 3)], 18.), vec![(0., 1), (20., 3)]);
    }
}
