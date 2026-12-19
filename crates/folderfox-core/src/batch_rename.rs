//! Pure dry-run Batch Rename planner with collision, cycle, and case-only
//! rename support (`FEN-031.1`).
//!
//! Nothing touches the filesystem until the caller explicitly executes the
//! validated [`RenamePlan`].

use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseMode {
    Keep,
    Lower,
    Upper,
}

#[derive(Clone, Debug, Default)]
pub struct RenameRule {
    pub find: String,
    pub replace: String,
    pub use_regex: bool,
    pub prefix: String,
    pub suffix: String,
    pub case_mode: Option<CaseMode>,
    /// Optional sequential numbering appended before extension: `(start, pad_width)`.
    pub number: Option<(u64, usize)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenameIssue {
    EmptyName,
    InvalidChars,
    ReservedName,
    Collision { target: String },
    ExistingConflict { target: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameStep {
    pub from: String,
    pub to: String,
    /// True if this step must bounce through a temporary sibling name
    /// (case-only rename on case-insensitive FS or cyclic swap `a -> b, b -> a`).
    pub needs_temp_hop: bool,
    pub issue: Option<RenameIssue>,
}

#[derive(Clone, Debug)]
pub struct RenamePlan {
    pub steps: Vec<RenameStep>,
}

impl RenamePlan {
    pub fn has_issues(&self) -> bool {
        self.steps.iter().any(|s| s.issue.is_some())
    }
}

fn is_invalid_filename(name: &str) -> Option<RenameIssue> {
    if name.trim().is_empty() {
        return Some(RenameIssue::EmptyName);
    }
    if name.contains(['/', '\\', '\0', ':', '*', '?', '"', '<', '>', '|'])
        || name == "."
        || name == ".."
    {
        return Some(RenameIssue::InvalidChars);
    }
    let stem = name
        .trim_end_matches([' ', '.'])
        .split('.')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    if reserved {
        return Some(RenameIssue::ReservedName);
    }
    None
}

fn split_stem_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    }
}

/// Builds a dry-run [`RenamePlan`] for `names` inside a single directory whose
/// full existing entry list is `existing_in_dir`.
pub fn plan_batch_rename(
    names: &[String],
    existing_in_dir: &[String],
    rule: &RenameRule,
    case_insensitive: bool,
) -> Result<RenamePlan, String> {
    let re = if rule.use_regex && !rule.find.is_empty() {
        Some(regex::Regex::new(&rule.find).map_err(|e| format!("invalid regular expression: {e}"))?)
    } else {
        None
    };

    let norm = |s: &str| {
        if case_insensitive { s.to_lowercase() } else { s.to_string() }
    };

    let source_keys: HashSet<String> = names.iter().map(|n| norm(n)).collect();
    let untouched_keys: HashSet<String> = existing_in_dir
        .iter()
        .map(|n| norm(n))
        .filter(|k| !source_keys.contains(k))
        .collect();

    let mut raw_targets: Vec<(String, String)> = Vec::with_capacity(names.len());
    for (idx, orig) in names.iter().enumerate() {
        let (stem, ext) = split_stem_ext(orig);
        let replaced_stem = if let Some(rx) = &re {
            rx.replace_all(stem, rule.replace.as_str()).into_owned()
        } else if !rule.find.is_empty() {
            stem.replace(&rule.find, &rule.replace)
        } else {
            stem.to_string()
        };
        let mut new_stem = format!("{}{}{}", rule.prefix, replaced_stem, rule.suffix);
        if let Some((start, width)) = rule.number {
            let num = start.saturating_add(idx as u64);
            let w = width.clamp(1, 12);
            new_stem.push_str(&format!("{num:0>w$}"));
        }
        let mut full = format!("{new_stem}{ext}");
        match rule.case_mode.unwrap_or(CaseMode::Keep) {
            CaseMode::Keep => {}
            CaseMode::Lower => full = full.to_lowercase(),
            CaseMode::Upper => full = full.to_uppercase(),
        }
        raw_targets.push((orig.clone(), full));
    }

    let mut target_counts: HashMap<String, usize> = HashMap::new();
    for (_, to) in &raw_targets {
        *target_counts.entry(norm(to)).or_insert(0) += 1;
    }

    let mut steps = Vec::with_capacity(raw_targets.len());
    for (from, to) in raw_targets {
        let from_k = norm(&from);
        let to_k = norm(&to);
        let mut issue = is_invalid_filename(&to);
        if issue.is_none() && *target_counts.get(&to_k).unwrap_or(&0) > 1 {
            issue = Some(RenameIssue::Collision { target: to.clone() });
        }
        if issue.is_none() && untouched_keys.contains(&to_k) {
            issue = Some(RenameIssue::ExistingConflict { target: to.clone() });
        }
        // Case-only rename on case-insensitive FS or cyclic/chain target overlapping a source.
        let case_only = case_insensitive && from != to && from_k == to_k;
        let overlaps_other_source = from_k != to_k && source_keys.contains(&to_k);
        steps.push(RenameStep {
            from,
            to,
            needs_temp_hop: case_only || overlaps_other_source,
            issue,
        });
    }

    Ok(RenamePlan { steps })
}

/// A predicted new name for one item when renaming by example.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExamplePrediction {
    pub new_name: String,
    pub confident: bool,
}

/// One inline piece of a name diff, for red/green highlighting in the preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffSpan {
    Same(String),
    Removed(String),
    Added(String),
}

impl DiffSpan {
    pub fn text(&self) -> &str {
        match self {
            DiffSpan::Same(text) | DiffSpan::Removed(text) | DiffSpan::Added(text) => text,
        }
    }
}

fn push_span(out: &mut Vec<DiffSpan>, span: DiffSpan) {
    if span.text().is_empty() {
        return;
    }
    let merged = match out.last_mut() {
        Some(DiffSpan::Same(prev)) => match &span {
            DiffSpan::Same(text) => {
                prev.push_str(text);
                true
            }
            _ => false,
        },
        Some(DiffSpan::Removed(prev)) => match &span {
            DiffSpan::Removed(text) => {
                prev.push_str(text);
                true
            }
            _ => false,
        },
        Some(DiffSpan::Added(prev)) => match &span {
            DiffSpan::Added(text) => {
                prev.push_str(text);
                true
            }
            _ => false,
        },
        None => false,
    };
    if !merged {
        out.push(span);
    }
}

fn push_middle_diff(out: &mut Vec<DiffSpan>, old: &str, new: &str) {
    if old.is_empty() {
        push_span(out, DiffSpan::Added(new.to_string()));
        return;
    }
    if new.is_empty() {
        push_span(out, DiffSpan::Removed(old.to_string()));
        return;
    }
    let a: Vec<char> = old.chars().collect();
    let b: Vec<char> = new.chars().collect();
    let (n, m) = (a.len(), b.len());
    if n.saturating_mul(m) > 200_000 {
        push_span(out, DiffSpan::Removed(old.to_string()));
        push_span(out, DiffSpan::Added(new.to_string()));
        return;
    }
    let stride = m + 1;
    let mut dp = vec![0u32; (n + 1) * stride];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * stride + j] = if a[i] == b[j] {
                dp[(i + 1) * stride + j + 1] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0usize, 0usize);
    let mut same = String::new();
    while i < n && j < m {
        if a[i] == b[j] {
            same.push(a[i]);
            i += 1;
            j += 1;
        } else {
            if !same.is_empty() {
                push_span(out, DiffSpan::Same(std::mem::take(&mut same)));
            }
            if dp[(i + 1) * stride + j] >= dp[i * stride + j + 1] {
                push_span(out, DiffSpan::Removed(a[i].to_string()));
                i += 1;
            } else {
                push_span(out, DiffSpan::Added(b[j].to_string()));
                j += 1;
            }
        }
    }
    if !same.is_empty() {
        push_span(out, DiffSpan::Same(same));
    }
    if i < n {
        push_span(out, DiffSpan::Removed(a[i..].iter().collect()));
    }
    if j < m {
        push_span(out, DiffSpan::Added(b[j..].iter().collect()));
    }
}

/// Character-level inline diff of two names. Concatenating `Same` + `Removed`
/// gives the old name; `Same` + `Added` gives the new one.
pub fn diff_name(old: &str, new: &str) -> Vec<DiffSpan> {
    if old == new {
        return if old.is_empty() { Vec::new() } else { vec![DiffSpan::Same(old.to_string())] };
    }
    let prefix = common_prefix_len(old, new);
    let old_rest = &old[prefix..];
    let new_rest = &new[prefix..];
    let suffix = common_suffix_len(old_rest, new_rest);
    let old_mid = &old_rest[..old_rest.len() - suffix];
    let new_mid = &new_rest[..new_rest.len() - suffix];
    let mut out = Vec::new();
    if prefix > 0 {
        out.push(DiffSpan::Same(old[..prefix].to_string()));
    }
    push_middle_diff(&mut out, old_mid, new_mid);
    if suffix > 0 {
        push_span(&mut out, DiffSpan::Same(old_rest[old_rest.len() - suffix..].to_string()));
    }
    out
}

fn common_prefix_len(a: &str, b: &str) -> usize {
    let mut len = 0;
    for (x, y) in a.chars().zip(b.chars()) {
        if x != y {
            break;
        }
        len += x.len_utf8();
    }
    len
}

fn common_suffix_len(a: &str, b: &str) -> usize {
    let mut len = 0;
    for (x, y) in a.chars().rev().zip(b.chars().rev()) {
        if x != y {
            break;
        }
        len += x.len_utf8();
    }
    len
}

fn diff_parts<'a>(old: &'a str, new: &'a str) -> (&'a str, &'a str, &'a str, &'a str) {
    let prefix = common_prefix_len(old, new);
    let old_rest = &old[prefix..];
    let new_rest = &new[prefix..];
    let suffix = common_suffix_len(old_rest, new_rest);
    let old_mid = &old_rest[..old_rest.len() - suffix];
    let new_mid = &new_rest[..new_rest.len() - suffix];
    let suffix_str = &old_rest[old_rest.len() - suffix..];
    (&old[..prefix], old_mid, new_mid, suffix_str)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaseOp {
    Lower,
    Upper,
    Title,
    CapitalizeFirst,
}

impl CaseOp {
    fn apply(self, text: &str) -> String {
        match self {
            CaseOp::Lower => text.to_lowercase(),
            CaseOp::Upper => text.to_uppercase(),
            CaseOp::Title => title_case(text),
            CaseOp::CapitalizeFirst => capitalize_first(text),
        }
    }
}

fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut new_word = true;
    for c in text.chars() {
        if c.is_alphabetic() {
            if new_word {
                out.extend(c.to_uppercase());
            } else {
                out.extend(c.to_lowercase());
            }
            new_word = false;
        } else {
            out.push(c);
            if !c.is_alphanumeric() {
                new_word = true;
            }
        }
    }
    out
}

fn capitalize_first(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut done = false;
    for c in text.chars() {
        if !done && c.is_alphabetic() {
            out.extend(c.to_uppercase());
            done = true;
        } else {
            out.push(c);
        }
    }
    out
}

fn trailing_digits(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    let mut i = text.len();
    while i > 0 && bytes[i - 1].is_ascii_digit() {
        i -= 1;
    }
    (i < text.len()).then(|| text.split_at(i))
}

fn parse_digits(digits: &str) -> Option<u64> {
    digits.parse::<u64>().ok()
}

fn format_number(value: u64, width: usize) -> String {
    if width == 0 { value.to_string() } else { format!("{value:0>width$}") }
}

fn common_width(values: &[u64], digits: &[&str]) -> Option<usize> {
    let max_width = digits.iter().map(|d| d.len()).max().unwrap_or(0).max(1);
    (1..=max_width).find(|width| {
        values.iter().zip(digits).all(|(value, digits)| format_number(*value, *width) == *digits)
    })
}

#[derive(Clone, Debug)]
enum TextMap {
    Identity,
    Constant(String),
    Prepend(String),
    Append(String),
    Replace { find: String, replace: String },
    InsertAt { after: String, text: String },
}

impl TextMap {
    fn apply(&self, text: &str) -> (String, bool) {
        match self {
            TextMap::Identity => (text.to_string(), true),
            TextMap::Constant(value) => (value.clone(), true),
            TextMap::Prepend(prefix) => (format!("{prefix}{text}"), true),
            TextMap::Append(suffix) => (format!("{text}{suffix}"), true),
            TextMap::Replace { find, replace } => {
                if text.contains(find.as_str()) {
                    (text.replacen(find.as_str(), replace.as_str(), 1), true)
                } else {
                    (text.to_string(), false)
                }
            }
            TextMap::InsertAt { after, text: insert } => match text.strip_prefix(after.as_str()) {
                Some(rest) => (format!("{after}{insert}{rest}"), true),
                None => (text.to_string(), false),
            },
        }
    }
}

fn text_map_from_pair(old: &str, new: &str) -> Option<TextMap> {
    if old == new {
        return Some(TextMap::Identity);
    }
    if !old.is_empty() {
        if let Some(suffix) = new.strip_prefix(old) {
            if !suffix.is_empty() {
                return Some(TextMap::Append(suffix.to_string()));
            }
        }
    }
    if !old.is_empty() {
        if let Some(prefix) = new.strip_suffix(old) {
            if !prefix.is_empty() {
                return Some(TextMap::Prepend(prefix.to_string()));
            }
        }
    }
    let (prefix, old_mid, new_mid, _suffix) = diff_parts(old, new);
    if !old_mid.is_empty() {
        return Some(TextMap::Replace {
            find: old_mid.to_string(),
            replace: new_mid.to_string(),
        });
    }
    if !new_mid.is_empty() {
        return Some(TextMap::InsertAt {
            after: prefix.to_string(),
            text: new_mid.to_string(),
        });
    }
    None
}

fn prefix_map_from_pairs(pairs: &[(&str, &str)]) -> Option<TextMap> {
    if pairs.is_empty() {
        return Some(TextMap::Identity);
    }
    if pairs.iter().all(|(old, new)| old == new) {
        return Some(TextMap::Identity);
    }
    if let Some((old, new)) = pairs.first() {
        if let Some(map) = text_map_from_pair(old, new) {
            if pairs.iter().all(|(old, new)| map.apply(old).0 == *new) {
                return Some(map);
            }
        }
    }
    if let Some((old, new)) = pairs.get(1) {
        if let Some(map) = text_map_from_pair(old, new) {
            if pairs.iter().all(|(old, new)| map.apply(old).0 == *new) {
                return Some(map);
            }
        }
    }
    let first_new = pairs.first()?.1;
    if pairs.iter().all(|(_, new)| *new == first_new) {
        return Some(TextMap::Constant(first_new.to_string()));
    }
    None
}

#[derive(Clone, Debug)]
enum NumberMode {
    Offset {
        prefix_map: TextMap,
        delta: i128,
        width: usize,
    },
    PerStem {
        separator: String,
        start: i128,
        step: i128,
        width: usize,
        confident: bool,
    },
    Sequential {
        prefix: String,
        start: i128,
        step: i128,
        width: usize,
        confident: bool,
    },
}

impl NumberMode {
    fn apply(&self, stem: &str, index: usize) -> (String, bool) {
        match self {
            NumberMode::Offset { prefix_map, delta, width } => {
                let Some((prefix, digits)) = trailing_digits(stem) else {
                    return (stem.to_string(), false);
                };
                let Some(value) = parse_digits(digits) else {
                    return (stem.to_string(), false);
                };
                let value = value as i128 + *delta;
                if !(0..=u64::MAX as i128).contains(&value) {
                    return (stem.to_string(), false);
                }
                let (prefix, map_ok) = prefix_map.apply(prefix);
                (format!("{prefix}{}", format_number(value as u64, *width)), map_ok)
            }
            NumberMode::PerStem { separator, start, step, width, confident } => {
                let value = *start + *step * index as i128;
                if !(0..=u64::MAX as i128).contains(&value) {
                    return (stem.to_string(), false);
                }
                (
                    format!("{stem}{separator}{}", format_number(value as u64, *width)),
                    *confident,
                )
            }
            NumberMode::Sequential { prefix, start, step, width, confident } => {
                let value = *start + *step * index as i128;
                if !(0..=u64::MAX as i128).contains(&value) {
                    return (stem.to_string(), false);
                }
                (format!("{prefix}{}", format_number(value as u64, *width)), *confident)
            }
        }
    }
}

#[derive(Clone, Debug)]
enum StemStrategy {
    Identity,
    Case(CaseOp),
    Prepend(String),
    Append(String),
    RemovePrefix(String),
    RemoveSuffix(String),
    Numbered(NumberMode),
    Replace {
        find: String,
        replace: String,
        confident: bool,
    },
    InsertAt {
        after: String,
        text: String,
        confident: bool,
    },
}

impl StemStrategy {
    fn apply(&self, stem: &str, index: usize) -> (String, bool) {
        match self {
            StemStrategy::Identity => (stem.to_string(), true),
            StemStrategy::Case(op) => (op.apply(stem), true),
            StemStrategy::Prepend(prefix) => (format!("{prefix}{stem}"), true),
            StemStrategy::Append(suffix) => (format!("{stem}{suffix}"), true),
            StemStrategy::RemovePrefix(prefix) => match stem.strip_prefix(prefix.as_str()) {
                Some(rest) => (rest.to_string(), true),
                None => (stem.to_string(), false),
            },
            StemStrategy::RemoveSuffix(suffix) => match stem.strip_suffix(suffix.as_str()) {
                Some(rest) => (rest.to_string(), true),
                None => (stem.to_string(), false),
            },
            StemStrategy::Numbered(mode) => mode.apply(stem, index),
            StemStrategy::Replace { find, replace, confident } => {
                if stem.contains(find.as_str()) {
                    (stem.replacen(find.as_str(), replace.as_str(), 1), *confident)
                } else {
                    (stem.to_string(), false)
                }
            }
            StemStrategy::InsertAt { after, text, confident } => {
                match stem.strip_prefix(after.as_str()) {
                    Some(rest) => (format!("{after}{text}{rest}"), *confident),
                    None => (stem.to_string(), false),
                }
            }
        }
    }
}

fn detect_affix(old_stems: &[&str], new_stems: &[&str]) -> Option<(StemStrategy, bool)> {
    if old_stems.is_empty() || old_stems.len() != new_stems.len() {
        return None;
    }
    let numeric = |text: &str| text.chars().all(|c| c.is_ascii_digit());
    // Suffix addition: new = old + suffix.
    let mut suffix: Option<&str> = None;
    let mut ok = true;
    for (old, new) in old_stems.iter().zip(new_stems) {
        if old.is_empty() {
            ok = false;
            break;
        }
        match new.strip_prefix(old) {
            Some(rest) if !rest.is_empty() && suffix.map_or(true, |s| s == rest) => suffix = Some(rest),
            _ => {
                ok = false;
                break;
            }
        }
    }
    if ok {
        if let Some(suffix) = suffix {
            return Some((StemStrategy::Append(suffix.to_string()), numeric(suffix)));
        }
    }
    // Prefix addition: new = prefix + old.
    let mut prefix: Option<&str> = None;
    let mut ok = true;
    for (old, new) in old_stems.iter().zip(new_stems) {
        if old.is_empty() {
            ok = false;
            break;
        }
        match new.strip_suffix(old) {
            Some(rest) if !rest.is_empty() && prefix.map_or(true, |p| p == rest) => prefix = Some(rest),
            _ => {
                ok = false;
                break;
            }
        }
    }
    if ok {
        if let Some(prefix) = prefix {
            return Some((StemStrategy::Prepend(prefix.to_string()), numeric(prefix)));
        }
    }
    // Prefix removal: old = prefix + new.
    let mut prefix: Option<&str> = None;
    let mut ok = true;
    for (old, new) in old_stems.iter().zip(new_stems) {
        if new.is_empty() {
            ok = false;
            break;
        }
        match old.strip_suffix(new) {
            Some(rest) if !rest.is_empty() && prefix.map_or(true, |p| p == rest) => prefix = Some(rest),
            _ => {
                ok = false;
                break;
            }
        }
    }
    if ok {
        if let Some(prefix) = prefix {
            return Some((StemStrategy::RemovePrefix(prefix.to_string()), numeric(prefix)));
        }
    }
    // Suffix removal: old = new + suffix.
    let mut suffix: Option<&str> = None;
    let mut ok = true;
    for (old, new) in old_stems.iter().zip(new_stems) {
        if new.is_empty() {
            ok = false;
            break;
        }
        match old.strip_prefix(new) {
            Some(rest) if !rest.is_empty() && suffix.map_or(true, |s| s == rest) => suffix = Some(rest),
            _ => {
                ok = false;
                break;
            }
        }
    }
    if ok {
        if let Some(suffix) = suffix {
            return Some((StemStrategy::RemoveSuffix(suffix.to_string()), numeric(suffix)));
        }
    }
    None
}

fn detect_numbering(old_stems: &[&str], new_stems: &[&str]) -> Option<NumberMode> {
    if old_stems.is_empty() || old_stems.len() != new_stems.len() {
        return None;
    }
    let mut new_parts: Vec<(&str, &str, u64)> = Vec::with_capacity(new_stems.len());
    for new in new_stems {
        let (prefix, digits) = trailing_digits(new)?;
        let value = parse_digits(digits)?;
        new_parts.push((prefix, digits, value));
    }
    let digits: Vec<&str> = new_parts.iter().map(|(_, digits, _)| *digits).collect();
    let values: Vec<u64> = new_parts.iter().map(|(_, _, value)| *value).collect();
    let width = common_width(&values, &digits)?;
    let prefixes: Vec<&str> = new_parts.iter().map(|(prefix, _, _)| *prefix).collect();

    let old_parts: Vec<Option<(&str, u64)>> = old_stems
        .iter()
        .map(|old| {
            let (prefix, digits) = trailing_digits(old)?;
            let value = parse_digits(digits)?;
            Some((prefix, value))
        })
        .collect();

    // Offset mode: all old stems are numbered and new = old + constant delta.
    if old_parts.iter().all(Option::is_some) {
        let old_vals: Vec<(&str, u64)> = old_parts.iter().filter_map(|part| *part).collect();
        let delta = values[0] as i128 - old_vals[0].1 as i128;
        let consistent = old_vals
            .iter()
            .zip(&values)
            .all(|((_, old_value), new_value)| *new_value as i128 - *old_value as i128 == delta);
        if consistent {
            let prefix_pairs: Vec<(&str, &str)> =
                old_vals.iter().map(|(prefix, _)| *prefix).zip(prefixes.iter().copied()).collect();
            if let Some(prefix_map) = prefix_map_from_pairs(&prefix_pairs) {
                return Some(NumberMode::Offset { prefix_map, delta, width });
            }
        }
    }

    let (step, confident) = if values.len() >= 2 {
        let step = values[1] as i128 - values[0] as i128;
        if step <= 0 {
            return None;
        }
        (step, true)
    } else {
        (1i128, false)
    };

    // Per-stem suffix numbering: new = old + separator + number.
    if old_stems.iter().all(|old| !old.is_empty()) {
        let mut separator: Option<&str> = None;
        let mut ok = true;
        for (old, new_prefix) in old_stems.iter().zip(&prefixes) {
            let Some(rest) = new_prefix.strip_prefix(*old) else {
                ok = false;
                break;
            };
            if rest.chars().any(|c| c.is_ascii_digit()) {
                ok = false;
                break;
            }
            if !separator.map_or(true, |s| s == rest) {
                ok = false;
                break;
            }
            separator = Some(rest);
        }
        if ok {
            if let Some(separator) = separator {
                return Some(NumberMode::PerStem {
                    separator: separator.to_string(),
                    start: values[0] as i128,
                    step,
                    width,
                    confident,
                });
            }
        }
    }

    // Template numbering: all new stems share one prefix before the number.
    let first_prefix = prefixes[0];
    if !prefixes.iter().all(|prefix| *prefix == first_prefix) {
        return None;
    }
    Some(NumberMode::Sequential {
        prefix: first_prefix.to_string(),
        start: values[0] as i128,
        step,
        width,
        confident,
    })
}

fn detect_stem_strategy(old_stems: &[&str], new_stems: &[&str]) -> StemStrategy {
    if old_stems.is_empty() || old_stems.len() != new_stems.len() {
        return StemStrategy::Identity;
    }
    if old_stems.iter().zip(new_stems).any(|(old, new)| old != new) {
        for op in [CaseOp::Upper, CaseOp::Lower, CaseOp::Title, CaseOp::CapitalizeFirst] {
            if old_stems.iter().zip(new_stems).all(|(old, new)| op.apply(old) == *new) {
                return StemStrategy::Case(op);
            }
        }
    }
    if old_stems.iter().zip(new_stems).all(|(old, new)| old == new) {
        return StemStrategy::Identity;
    }
    let affix = detect_affix(old_stems, new_stems);
    if let Some((strategy, false)) = &affix {
        return strategy.clone();
    }
    if let Some(mode) = detect_numbering(old_stems, new_stems) {
        return StemStrategy::Numbered(mode);
    }
    if let Some((strategy, true)) = affix {
        return strategy;
    }

    let (prefix, old_mid, new_mid, suffix) = diff_parts(old_stems[0], new_stems[0]);
    if !old_mid.is_empty() {
        let find = old_mid.to_string();
        let replace = new_mid.to_string();
        if old_stems.len() > 1 {
            let verified = old_stems
                .iter()
                .zip(new_stems)
                .skip(1)
                .all(|(old, new)| old.replacen(&find, &replace, 1) == *new);
            if verified {
                return StemStrategy::Replace { find, replace, confident: true };
            }
            let (_, old_mid1, new_mid1, _) = diff_parts(old_stems[1], new_stems[1]);
            if !old_mid1.is_empty() {
                let find1 = old_mid1.to_string();
                let replace1 = new_mid1.to_string();
                if old_stems
                    .iter()
                    .zip(new_stems)
                    .all(|(old, new)| old.replacen(&find1, &replace1, 1) == *new)
                {
                    return StemStrategy::Replace {
                        find: find1,
                        replace: replace1,
                        confident: true,
                    };
                }
            }
            return StemStrategy::Replace { find, replace, confident: false };
        }
        let confident = find.chars().count() >= 2 && find != old_stems[0];
        return StemStrategy::Replace { find, replace, confident };
    }
    if !new_mid.is_empty() {
        let after = prefix.to_string();
        let text = new_mid.to_string();
        if old_stems.len() > 1 {
            let verified = old_stems.iter().zip(new_stems).skip(1).all(|(old, new)| {
                old.strip_prefix(after.as_str())
                    .map(|rest| format!("{after}{text}{rest}"))
                    .as_deref()
                    == Some(*new)
            });
            return StemStrategy::InsertAt { after, text, confident: verified };
        }
        let confident = !prefix.is_empty() && !suffix.is_empty();
        return StemStrategy::InsertAt { after, text, confident };
    }
    StemStrategy::Identity
}

#[derive(Clone, Debug)]
enum ExtStrategy {
    Keep,
    Map {
        pairs: Vec<(String, String)>,
        confident: bool,
    },
}

impl ExtStrategy {
    fn apply(&self, ext: &str) -> String {
        match self {
            ExtStrategy::Keep => ext.to_string(),
            ExtStrategy::Map { pairs, .. } => pairs
                .iter()
                .find(|(old, _)| ext.eq_ignore_ascii_case(old.as_str()))
                .map(|(_, new)| new.clone())
                .unwrap_or_else(|| ext.to_string()),
        }
    }

    fn confident(&self) -> bool {
        match self {
            ExtStrategy::Keep => true,
            ExtStrategy::Map { confident, .. } => *confident,
        }
    }
}

fn detect_ext(pairs: &[(&str, &str)]) -> ExtStrategy {
    if pairs.is_empty() || pairs.iter().all(|(old, new)| old == new) {
        return ExtStrategy::Keep;
    }
    let mut map: Vec<(String, String)> = Vec::new();
    let mut confident = true;
    for (old, new) in pairs {
        if old == new {
            continue;
        }
        if let Some((_, existing)) = map.iter().find(|(key, _)| key.eq_ignore_ascii_case(old)) {
            if existing != new {
                confident = false;
            }
        } else {
            map.push((old.to_string(), new.to_string()));
        }
    }
    for (old, new) in pairs {
        if old == new
            && map
                .iter()
                .any(|(key, value)| key.eq_ignore_ascii_case(old) && value != new)
        {
            confident = false;
        }
    }
    if map.is_empty() {
        ExtStrategy::Keep
    } else {
        ExtStrategy::Map { pairs: map, confident }
    }
}

/// Infers new names for every item from one or two filename examples.
/// The first one (and second, when provided) keeps the exact example text.
pub fn infer_from_example(
    originals: &[&str],
    example_0: &str,
    example_1: Option<&str>,
) -> Vec<ExamplePrediction> {
    if originals.is_empty() {
        return Vec::new();
    }
    let example_1 = example_1.filter(|text| !text.is_empty());
    let mut example_indices = vec![0usize];
    let mut example_targets = vec![example_0];
    if originals.len() >= 2 {
        if let Some(second) = example_1 {
            example_indices.push(1);
            example_targets.push(second);
        }
    }
    let mut old_stems: Vec<&str> = Vec::new();
    let mut new_stems: Vec<&str> = Vec::new();
    let mut ext_pairs: Vec<(&str, &str)> = Vec::new();
    for (index, target) in example_indices.iter().zip(&example_targets) {
        let old = originals[*index];
        let target: &str = target;
        let (old_stem, old_ext) = split_stem_ext(old);
        let (new_stem, new_ext) = split_stem_ext(target);
        old_stems.push(old_stem);
        new_stems.push(new_stem);
        ext_pairs.push((old_ext, new_ext));
    }
    let strategy = detect_stem_strategy(&old_stems, &new_stems);
    let ext = detect_ext(&ext_pairs);
    let ext_confident = ext.confident();
    let mut out = Vec::with_capacity(originals.len());
    for (index, original) in originals.iter().enumerate() {
        if let Some(pos) = example_indices.iter().position(|i| *i == index) {
            out.push(ExamplePrediction { new_name: example_targets[pos].to_string(), confident: true });
            continue;
        }
        let (old_stem, old_ext) = split_stem_ext(original);
        let (new_stem, row_confident) = strategy.apply(old_stem, index);
        let new_ext = ext.apply(old_ext);
        out.push(ExamplePrediction {
            new_name: format!("{new_stem}{new_ext}"),
            confident: row_confident && ext_confident,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_collisions_existing_conflicts_and_case_only_cycles() {
        let files = vec!["a.txt".into(), "b.txt".into()];
        let existing = vec!["a.txt".into(), "b.txt".into(), "taken.txt".into()];

        // Swap cycle: a.txt -> b.txt? Let's test numbering & collision.
        let collide = RenameRule { find: "a".into(), replace: "b".into(), ..Default::default() };
        let plan = plan_batch_rename(&files, &existing, &collide, true).unwrap();
        assert!(plan.has_issues());
        assert!(matches!(plan.steps[0].issue, Some(RenameIssue::Collision { .. })));

        // Case-only rename requires temp hop on Windows.
        let upper = RenameRule { case_mode: Some(CaseMode::Upper), ..Default::default() };
        let plan = plan_batch_rename(&["readme.md".into()], &["readme.md".into()], &upper, true).unwrap();
        assert!(!plan.has_issues());
        assert_eq!(plan.steps[0].to, "README.MD");
        assert!(plan.steps[0].needs_temp_hop);

        // Existing conflict with untouched file.
        let clash = RenameRule { find: "a".into(), replace: "taken".into(), ..Default::default() };
        let plan = plan_batch_rename(&["a.txt".into()], &existing, &clash, true).unwrap();
        assert!(matches!(plan.steps[0].issue, Some(RenameIssue::ExistingConflict { .. })));
    }

    fn names(predictions: &[ExamplePrediction]) -> Vec<&str> {
        predictions.iter().map(|p| p.new_name.as_str()).collect()
    }

    #[test]
    fn infers_prefix_suffix_addition_and_removal() {
        let preds = infer_from_example(&["a.txt", "b.txt", "c.txt"], "new_a.txt", None);
        assert_eq!(names(&preds), ["new_a.txt", "new_b.txt", "new_c.txt"]);
        assert!(preds.iter().all(|p| p.confident));

        let preds = infer_from_example(&["a.txt", "b.txt"], "a_backup.txt", None);
        assert_eq!(names(&preds), ["a_backup.txt", "b_backup.txt"]);
        assert!(preds.iter().all(|p| p.confident));

        let preds = infer_from_example(&["a.txt", "b.txt"], "a_backup.txt", Some("b_backup.txt"));
        assert_eq!(names(&preds), ["a_backup.txt", "b_backup.txt"]);

        let preds = infer_from_example(&["old_a.txt", "old_b.txt"], "a.txt", None);
        assert_eq!(names(&preds), ["a.txt", "b.txt"]);
        assert!(preds.iter().all(|p| p.confident));

        let preds = infer_from_example(&["a_old.txt", "b_old.txt"], "a.txt", None);
        assert_eq!(names(&preds), ["a.txt", "b.txt"]);
        assert!(preds.iter().all(|p| p.confident));
    }

    #[test]
    fn infers_substring_replacement_and_stripping() {
        let preds = infer_from_example(
            &["IMG_001.jpg", "IMG_002.jpg", "IMG_003.jpg"],
            "vacation_001.jpg",
            None,
        );
        assert_eq!(names(&preds), ["vacation_001.jpg", "vacation_002.jpg", "vacation_003.jpg"]);
        assert!(preds.iter().all(|p| p.confident));

        let preds = infer_from_example(
            &["[draft] report.txt", "[draft] notes.txt", "plain.txt"],
            "report.txt",
            None,
        );
        assert_eq!(names(&preds), ["report.txt", "notes.txt", "plain.txt"]);
        assert!(preds[0].confident && preds[1].confident);
        assert!(!preds[2].confident);
    }

    #[test]
    fn infers_case_conversions() {
        let preds = infer_from_example(&["REPORT.TXT", "NOTES.TXT"], "report.txt", None);
        assert_eq!(names(&preds), ["report.txt", "notes.txt"]);
        assert!(preds.iter().all(|p| p.confident));

        let preds = infer_from_example(&["report.txt", "notes.txt"], "REPORT.TXT", None);
        assert_eq!(names(&preds), ["REPORT.TXT", "NOTES.TXT"]);

        let preds = infer_from_example(&["hello world.txt", "mixed case.txt"], "Hello World.txt", None);
        assert_eq!(names(&preds), ["Hello World.txt", "Mixed Case.txt"]);
        assert!(preds.iter().all(|p| p.confident));

        let preds = infer_from_example(&["foo_bar.txt", "baz_qux.txt"], "Foo_bar.txt", None);
        assert_eq!(names(&preds), ["Foo_bar.txt", "Baz_qux.txt"]);
    }

    #[test]
    fn infers_sequential_numbering() {
        // One example: infer numbering, but flag rows beyond the example as uncertain.
        let preds = infer_from_example(&["a.jpg", "b.jpg", "c.jpg"], "photo_01.jpg", None);
        assert_eq!(names(&preds), ["photo_01.jpg", "photo_02.jpg", "photo_03.jpg"]);
        assert!(preds[0].confident);
        assert!(!preds[1].confident && !preds[2].confident);

        // Two examples confirm the base, start value and zero-pad width.
        let preds =
            infer_from_example(&["a.jpg", "b.jpg", "c.jpg"], "photo_01.jpg", Some("photo_02.jpg"));
        assert_eq!(names(&preds), ["photo_01.jpg", "photo_02.jpg", "photo_03.jpg"]);
        assert!(preds.iter().all(|p| p.confident));

        // Numbering kept from the original names with a new prefix and width.
        let preds = infer_from_example(
            &["IMG_001.jpg", "IMG_002.jpg", "IMG_003.jpg"],
            "vacation_01.jpg",
            Some("vacation_02.jpg"),
        );
        assert_eq!(names(&preds), ["vacation_01.jpg", "vacation_02.jpg", "vacation_03.jpg"]);
        assert!(preds.iter().all(|p| p.confident));

        // Same template appended to each own stem.
        let preds =
            infer_from_example(&["report.txt", "notes.txt", "memo.txt"], "report_1.txt", Some("notes_2.txt"));
        assert_eq!(names(&preds), ["report_1.txt", "notes_2.txt", "memo_3.txt"]);
        assert!(preds.iter().all(|p| p.confident));

        // Offset numbering.
        let preds =
            infer_from_example(&["file_1.txt", "file_2.txt", "file_5.txt"], "doc_10.txt", Some("doc_11.txt"));
        assert_eq!(names(&preds), ["doc_10.txt", "doc_11.txt", "doc_14.txt"]);

        // Zero-padding and the 9 -> 10 transition.
        let preds =
            infer_from_example(&["file_1.txt", "file_2.txt", "file_3.txt"], "doc_01.txt", Some("doc_02.txt"));
        assert_eq!(names(&preds), ["doc_01.txt", "doc_02.txt", "doc_03.txt"]);
        let preds =
            infer_from_example(&["file_9.jpg", "file_10.jpg", "file_11.jpg"], "doc_09.jpg", Some("doc_10.jpg"));
        assert_eq!(names(&preds), ["doc_09.jpg", "doc_10.jpg", "doc_11.jpg"]);
    }

    #[test]
    fn infers_extension_change() {
        let preds = infer_from_example(&["a.jpeg", "b.jpeg", "c.png"], "a.jpg", None);
        assert_eq!(names(&preds), ["a.jpg", "b.jpg", "c.png"]);
        assert!(preds.iter().all(|p| p.confident));

        let preds = infer_from_example(&["a.jpeg", "b.jpeg"], "a.jpg", Some("b.jpg"));
        assert_eq!(names(&preds), ["a.jpg", "b.jpg"]);

        let preds = infer_from_example(&["README", "notes"], "README.md", None);
        assert_eq!(names(&preds), ["README.md", "notes.md"]);

        let preds = infer_from_example(&["IMG_1.jpeg", "IMG_2.jpeg"], "photo_1.jpg", None);
        assert_eq!(names(&preds), ["photo_1.jpg", "photo_2.jpg"]);
        assert!(preds.iter().all(|p| p.confident));
    }

    #[test]
    fn keeps_examples_exact_and_marks_unreliable_rows() {
        let preds = infer_from_example(&["a.txt", "b.txt"], "z.txt", None);
        assert_eq!(names(&preds), ["z.txt", "b.txt"]);
        assert!(preds[0].confident);
        assert!(!preds[1].confident);

        let preds =
            infer_from_example(&["a.txt", "b.txt", "c.txt"], "photo_a.txt", Some("special.txt"));
        assert_eq!(names(&preds), ["photo_a.txt", "special.txt", "photo_c.txt"]);
        assert!(preds[0].confident && preds[1].confident);
        assert!(!preds[2].confident);

        assert!(infer_from_example(&[], "a.txt", None).is_empty());
    }

    fn old_name(spans: &[DiffSpan]) -> String {
        spans
            .iter()
            .filter_map(|span| match span {
                DiffSpan::Same(text) | DiffSpan::Removed(text) => Some(text.as_str()),
                DiffSpan::Added(_) => None,
            })
            .collect()
    }

    fn new_name(spans: &[DiffSpan]) -> String {
        spans
            .iter()
            .filter_map(|span| match span {
                DiffSpan::Same(text) | DiffSpan::Added(text) => Some(text.as_str()),
                DiffSpan::Removed(_) => None,
            })
            .collect()
    }

    #[test]
    fn diff_name_marks_removed_and_added_spans() {
        assert_eq!(
            diff_name("IMG_001.jpg", "vacation_001.jpg"),
            vec![
                DiffSpan::Removed("IMG".into()),
                DiffSpan::Added("vacation".into()),
                DiffSpan::Same("_001.jpg".into()),
            ]
        );
        assert_eq!(
            diff_name("a.txt", "a_old.txt"),
            vec![
                DiffSpan::Same("a".into()),
                DiffSpan::Added("_old".into()),
                DiffSpan::Same(".txt".into()),
            ]
        );
        assert_eq!(diff_name("same.txt", "same.txt"), vec![DiffSpan::Same("same.txt".into())]);
        assert!(diff_name("", "").is_empty());

        let spans = diff_name("фото_1.jpg", "фото_2.jpg");
        assert_eq!(old_name(&spans), "фото_1.jpg");
        assert_eq!(new_name(&spans), "фото_2.jpg");
        assert_eq!(
            spans,
            vec![
                DiffSpan::Same("фото_".into()),
                DiffSpan::Removed("1".into()),
                DiffSpan::Added("2".into()),
                DiffSpan::Same(".jpg".into()),
            ]
        );

        for (old, new) in [
            ("report_draft_v2.txt", "report_v2.txt"),
            ("a.txt", "a"),
            ("", "new.txt"),
            ("old.txt", ""),
        ] {
            let spans = diff_name(old, new);
            assert_eq!(old_name(&spans), old);
            assert_eq!(new_name(&spans), new);
            assert!(spans.iter().all(|span| !span.text().is_empty()));
        }
    }
}
