//! Pure model for dynamic Windows Property System columns (`IPropertyStore`):
//! visible-window request planner (±30 rows), typed comparison, and bounded cache.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const MAX_PROPERTY_COLUMNS: usize = 8;
pub const MAX_CACHE_ENTRIES: usize = 100_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropColumn {
    /// Canonical Windows property name, e.g. `"System.Media.Duration"`.
    pub canonical: String,
    /// Localized display label shown in the table header.
    pub label: String,
    pub width: f32,
    pub right_align: bool,
}

/// Typed property value read from `PROPVARIANT`, paired with its display text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PropValue {
    Empty,
    Text(String),
    Number { raw: i64, display: String },
    Unsigned { raw: u64, display: String },
    Date { unix_ms: i64, display: String },
}

impl PropValue {
    pub fn display(&self) -> &str {
        match self {
            PropValue::Empty => "",
            PropValue::Text(s)
            | PropValue::Number { display: s, .. }
            | PropValue::Unsigned { display: s, .. }
            | PropValue::Date { display: s, .. } => s,
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, PropValue::Empty)
    }

    /// Compares two typed values; empty values always sort last regardless of direction.
    pub fn cmp_typed(&self, other: &Self, asc: bool) -> Ordering {
        match (self.is_empty(), other.is_empty()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Greater,
            (false, true) => return Ordering::Less,
            (false, false) => {}
        }
        let ord = match (self, other) {
            (PropValue::Number { raw: a, .. }, PropValue::Number { raw: b, .. }) => a.cmp(b),
            (PropValue::Unsigned { raw: a, .. }, PropValue::Unsigned { raw: b, .. }) => a.cmp(b),
            (PropValue::Date { unix_ms: a, .. }, PropValue::Date { unix_ms: b, .. }) => a.cmp(b),
            _ => self.display().to_lowercase().cmp(&other.display().to_lowercase()),
        };
        if asc { ord } else { ord.reverse() }
    }
}

/// Plans which row indices to fetch first: visible rows, then up to `margin`
/// rows ahead, then up to `margin` rows behind, capped at `max_batch`.
pub fn plan_visible_requests(
    first_visible: usize,
    last_visible: usize,
    total: usize,
    margin: usize,
    max_batch: usize,
    needs_fetch: impl Fn(usize) -> bool,
) -> Vec<usize> {
    if total == 0 || max_batch == 0 {
        return Vec::new();
    }
    let start = first_visible.min(total - 1);
    let end = last_visible.min(total - 1);
    let mut out = Vec::new();

    for i in start..=end {
        if out.len() >= max_batch {
            return out;
        }
        if needs_fetch(i) {
            out.push(i);
        }
    }
    let ahead_end = (end + 1 + margin).min(total);
    for i in (end + 1)..ahead_end {
        if out.len() >= max_batch {
            return out;
        }
        if needs_fetch(i) {
            out.push(i);
        }
    }
    let behind_start = start.saturating_sub(margin);
    for i in (behind_start..start).rev() {
        if out.len() >= max_batch {
            return out;
        }
        if needs_fetch(i) {
            out.push(i);
        }
    }
    out
}

/// Bounded in-memory cache of property values keyed by `(path, size, mtime_ms)`.
#[derive(Default)]
pub struct PropCache {
    entries: HashMap<PathBuf, (u64, i64, Vec<PropValue>)>,
}

impl PropCache {
    pub fn get(&self, path: &PathBuf, size: u64, mtime_ms: i64) -> Option<&[PropValue]> {
        let (s, m, vals) = self.entries.get(path)?;
        (*s == size && *m == mtime_ms).then_some(vals.as_slice())
    }

    pub fn insert(&mut self, path: PathBuf, size: u64, mtime_ms: i64, vals: Vec<PropValue>) {
        if self.entries.len() >= MAX_CACHE_ENTRIES && !self.entries.contains_key(&path) {
            // Evict 1/8th of the cache instead of clearing everything at once.
            let drop_n = MAX_CACHE_ENTRIES / 8;
            let keys: Vec<PathBuf> = self.entries.keys().take(drop_n).cloned().collect();
            for k in keys {
                self.entries.remove(&k);
            }
        }
        self.entries.insert(path, (size, mtime_ms, vals));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planner_prioritizes_visible_then_ahead_then_behind() {
        let plan = plan_visible_requests(10, 12, 50, 2, 10, |i| i != 11);
        assert_eq!(plan, vec![10, 12, 13, 14, 9, 8]);
    }

    #[test]
    fn empty_always_sorts_last() {
        let a = PropValue::Unsigned { raw: 100, display: "100".into() };
        let b = PropValue::Unsigned { raw: 200, display: "200".into() };
        assert_eq!(a.cmp_typed(&b, true), Ordering::Less);
        assert_eq!(a.cmp_typed(&b, false), Ordering::Greater);
        assert_eq!(PropValue::Empty.cmp_typed(&a, true), Ordering::Greater);
        assert_eq!(PropValue::Empty.cmp_typed(&a, false), Ordering::Greater);
    }
}
