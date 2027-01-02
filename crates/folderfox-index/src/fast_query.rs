//! Searching a fast index segment: a substring scan over the lowercased
//! names, and the first hits of the wanted order over all of them. A child
//! of `index`.

use super::fast_format::Segment;
use super::*;
use memchr::memmem::Finder;

/// What a search result is ordered by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortBy {
    Name,
    Size,
    Modified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Order {
    pub by: SortBy,
    pub desc: bool,
}

struct Query {
    text: String,
    whole_path: bool,
    wild: bool,
}

/// Entries checked between two looks at `cancelled`.
const CHECK_EVERY: usize = 8192;

/// The segment with the changes made since: as [`search`] does, `limit` hits
/// at most, the first ones of `order` (sizes and dates that are not known
/// come last, and folders have no size).
///
/// Uses diacritic-aware folding and falls back to the flipped EN<->RU keyboard
/// layout when the direct query produces no hits.
pub(super) fn search(
    seg: &Segment,
    changes: &Changes,
    query: &str,
    limit: usize,
    order: Option<Order>,
    cancelled: &dyn Fn() -> bool,
) -> Vec<(PathBuf, bool)> {
    let raw = query.trim();
    let q = crate::fold::fold_for_search(raw);
    if q.is_empty() || limit == 0 {
        return Vec::new();
    }
    let hits = search_once(seg, changes, &q, limit, order, cancelled);
    if !hits.is_empty() || cancelled() {
        return hits;
    }
    let Some(flipped) = crate::fold::flip_en_ru_layout(raw) else {
        return hits;
    };
    let fq = crate::fold::fold_for_search(&flipped);
    if fq.is_empty() || fq == q {
        return hits;
    }
    search_once(seg, changes, &fq, limit, order, cancelled)
}

fn search_once(
    seg: &Segment,
    changes: &Changes,
    q: &str,
    limit: usize,
    order: Option<Order>,
    cancelled: &dyn Fn() -> bool,
) -> Vec<(PathBuf, bool)> {
    let (whole_path, wild) = (q.contains(['/', '\\']), q.contains(['*', '?']));
    let query = Query {
        text: if whole_path { q.replace('\\', "/") } else { q.to_string() },
        whole_path,
        wild,
    };

    // Entries of the changed folders.
    let mut found: Vec<(Key, PathBuf, bool)> = Vec::new();
    for (n, (path, child)) in changes.listed().enumerate() {
        if n % 4096 == 0 && cancelled() {
            return Vec::new();
        }
        if path_matches_query(&path.to_string_lossy(), &query.text, whole_path, wild) {
            let key = order.map_or(Key::Number(0), |o| Key::new(o, &child.name, child.is_dir, child.meta));
            found.push((key, path, child.is_dir));
            if order.is_none() && found.len() >= limit {
                break;
            }
        }
    }
    // A changed folder lists everything in it: its entries are taken above.
    let visible = |i: u32| {
        let path = seg.path(i);
        let listed = !changes.dirs.is_empty()
            && path.parent().is_some_and(|p| changes.dirs.contains_key(&crate::index_changes::key(&p.to_string_lossy())));
        (!listed && changes.visible(&path)).then_some(path)
    };

    let Some(order) = order else {
        if found.len() < limit {
            matches(seg, &query, cancelled, &mut |i| {
                if let Some(path) = visible(i) {
                    found.push((Key::Number(0), path, seg.is_dir(i)));
                }
                found.len() < limit
            });
        }
        return found.into_iter().map(|(_, path, is_dir)| (path, is_dir)).collect();
    };

    let key = |i: u32| Key::new(order, seg.name(i), seg.is_dir(i), seg.meta(i));
    let mut take = |i: u32, room: &mut usize| {
        if let Some(path) = visible(i) {
            found.push((key(i), path, seg.is_dir(i)));
            *room -= 1;
        }
        *room > 0
    };
    if order.by == SortBy::Name {
        let mut hits = Vec::new();
        matches(seg, &query, cancelled, &mut |i| {
            hits.push(i);
            true
        });
        let cmp = |a: &u32, b: &u32| {
            let names = seg.folded(*a).cmp(seg.folded(*b));
            (if order.desc { names.reverse() } else { names }).then(a.cmp(b))
        };
        first_of(&mut hits, limit, cancelled, cmp, |&i, room| take(i, room));
    } else {
        let mut hits = Vec::new();
        matches(seg, &query, cancelled, &mut |i| {
            hits.push((number(order, seg.is_dir(i), seg.meta(i)), i));
            true
        });
        first_of(&mut hits, limit, cancelled, Ord::cmp, |&(_, i), room| take(i, room));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0, order.desc));
    found.truncate(limit);
    found.into_iter().map(|(_, path, is_dir)| (path, is_dir)).collect()
}

/// Hands `hits` to `take` in the order of `cmp` until `limit` were accepted,
/// sorting no more of them than needed.
fn first_of<T>(
    hits: &mut [T],
    limit: usize,
    cancelled: &dyn Fn() -> bool,
    cmp: impl Fn(&T, &T) -> std::cmp::Ordering,
    mut take: impl FnMut(&T, &mut usize) -> bool,
) {
    let (mut rest, mut room, mut part) = (hits, limit, limit.max(256));
    while !rest.is_empty() && !cancelled() {
        let n = part.min(rest.len());
        if n < rest.len() {
            rest.select_nth_unstable_by(n - 1, &cmp);
        }
        let (head, tail) = rest.split_at_mut(n);
        head.sort_unstable_by(&cmp);
        for hit in head {
            if !take(hit, &mut room) {
                return;
            }
        }
        rest = tail;
        // Many hits are gone from the disk: look further ahead each time.
        part = part.saturating_mul(2);
    }
}

enum Key {
    Number(u64),
    Name(String),
}

impl Key {
    fn new(order: Order, name: &str, is_dir: bool, meta: Option<(u64, u32)>) -> Key {
        match order.by {
            SortBy::Name => Key::Name(crate::fold::fold_for_search(name)),
            _ => Key::Number(number(order, is_dir, meta)),
        }
    }

    fn cmp(&self, other: &Key, desc: bool) -> std::cmp::Ordering {
        match (self, other) {
            (Key::Name(a), Key::Name(b)) if desc => b.cmp(a),
            (Key::Name(a), Key::Name(b)) => a.cmp(b),
            (Key::Number(a), Key::Number(b)) => a.cmp(b),
            _ => std::cmp::Ordering::Equal,
        }
    }
}

/// Size or date as a number that sorts upwards in the wanted order.
fn number(order: Order, is_dir: bool, meta: Option<(u64, u32)>) -> u64 {
    let value = match (order.by, meta) {
        (SortBy::Size, Some((size, _))) if !is_dir => size,
        (SortBy::Modified, Some((_, mtime))) => mtime as u64,
        _ => return u64::MAX,
    };
    let value = value.min(u64::MAX - 1);
    if order.desc { u64::MAX - 1 - value } else { value }
}

/// Calls `hit` for every matching entry, in the order of the segment, until
/// it returns false.
fn matches(seg: &Segment, q: &Query, cancelled: &dyn Fn() -> bool, hit: &mut dyn FnMut(u32) -> bool) {
    if q.whole_path {
        return if q.wild { wild_paths(seg, q, cancelled, hit) } else { plain_paths(seg, q, cancelled, hit) };
    }
    let literal = if q.wild { longest_literal(&q.text) } else { &q.text };
    if literal.is_empty() {
        for i in 0..seg.len() {
            if (i as usize).is_multiple_of(CHECK_EVERY) && cancelled() {
                return;
            }
            if crate::util::name_matches(&q.text, seg.folded(i)) && !hit(i) {
                return;
            }
        }
        return;
    }
    let (names, finder) = (seg.all_folded(), Finder::new(literal));
    let (mut at, mut entry, mut checked) = (0, 0, 0usize);
    while let Some(found) = names.get(at..).and_then(|rest| finder.find(rest)) {
        entry = entry_at(seg, entry, at + found);
        if (!q.wild || crate::util::name_matches(&q.text, seg.folded(entry))) && !hit(entry) {
            return;
        }
        entry += 1;
        if entry >= seg.len() {
            return;
        }
        at = seg.fold_start(entry);
        checked += 1;
        if checked.is_multiple_of(CHECK_EVERY) && cancelled() {
            return;
        }
    }
}

/// The part of a wildcard pattern without wildcards that narrows it most.
fn longest_literal(pattern: &str) -> &str {
    pattern.split(['*', '?']).max_by_key(|p| p.len()).unwrap_or("")
}

/// The entry whose lowercased name covers byte `at`, `from` or later. Common
/// queries hit nearly every name, so close entries are tried first.
fn entry_at(seg: &Segment, from: u32, at: usize) -> u32 {
    let (mut low, mut step) = (from, 1u32);
    loop {
        let next = low.saturating_add(step).min(seg.len());
        if next == seg.len() || seg.fold_start(next) > at {
            return super::fast_format::partition(low + 1, next, |i| seg.fold_start(i) <= at) - 1;
        }
        low = next;
        step = step.saturating_mul(2);
    }
}

/// The lowercased path of entry `i` with `/` as the separator.
fn lower_path(seg: &Segment, i: u32, out: &mut String) {
    let mut parts = vec![i];
    while let Some(p) = seg.parent(parts[parts.len() - 1]) {
        parts.push(p);
    }
    out.clear();
    for (n, &p) in parts.iter().rev().enumerate() {
        if n == 0 {
            // A root is a whole path; its folded name is only the end.
            let root = crate::fold::fold_for_search(seg.name(p));
            out.push_str(&if cfg!(windows) { root.replace('\\', "/") } else { root });
        } else {
            if !out.ends_with('/') {
                out.push('/');
            }
            out.push_str(seg.folded(p));
        }
    }
}

/// A path query without wildcards. The path of an entry has it when the path
/// of its folder does, or when the match ends in the entry's own name: then
/// the name starts with what follows the last `/` of the query.
fn plain_paths(seg: &Segment, q: &Query, cancelled: &dyn Fn() -> bool, hit: &mut dyn FnMut(u32) -> bool) {
    let Some((head, tail)) = q.text.rsplit_once('/') else { return };
    let head_name = head.rsplit('/').next().unwrap_or(head);
    let whole_name = head.contains('/');
    let mut matched = vec![0u64; seg.len() as usize / 64 + 1];
    // (folder, its path has the query, its path ends with `head`)
    let mut folder = (None, false, false);
    let mut path = String::new();
    for i in 0..seg.len() {
        if (i as usize).is_multiple_of(CHECK_EVERY) && cancelled() {
            return;
        }
        let ok = match seg.parent(i) {
            None => {
                lower_path(seg, i, &mut path);
                path.contains(&q.text)
            }
            Some(p) => {
                if folder.0 != Some(p) {
                    let has = matched[p as usize / 64] >> (p % 64) & 1 == 1;
                    // Most folders are ruled out by their own name.
                    let name = seg.folded(p);
                    let maybe = seg.parent(p).is_none()
                        || if whole_name { name == head_name } else { name.ends_with(head_name) };
                    let ends = !has && maybe && {
                        lower_path(seg, p, &mut path);
                        let trimmed = path.strip_suffix('/').unwrap_or(&path);
                        trimmed.ends_with(head)
                    };
                    folder = (Some(p), has, ends);
                }
                folder.1 || (folder.2 && seg.folded(i).starts_with(tail))
            }
        };
        if ok {
            matched[i as usize / 64] |= 1 << (i % 64);
            if !hit(i) {
                return;
            }
        }
    }
}

fn wild_paths(seg: &Segment, q: &Query, cancelled: &dyn Fn() -> bool, hit: &mut dyn FnMut(u32) -> bool) {
    let finder = Finder::new(longest_literal(&q.text));
    let mut folder = None;
    let mut path = String::new();
    let mut folder_len = 0;
    for i in 0..seg.len() {
        if (i as usize).is_multiple_of(CHECK_EVERY) && cancelled() {
            return;
        }
        match seg.parent(i) {
            None => lower_path(seg, i, &mut path),
            Some(p) => {
                if folder != Some(p) {
                    lower_path(seg, p, &mut path);
                    if !path.ends_with('/') {
                        path.push('/');
                    }
                    (folder, folder_len) = (Some(p), path.len());
                }
                path.truncate(folder_len);
                path.push_str(seg.folded(i));
            }
        }
        if finder.find(path.as_bytes()).is_some() && crate::util::name_matches(&q.text, &path) && !hit(i) {
            return;
        }
    }
}
