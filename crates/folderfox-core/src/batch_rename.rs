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
        Some(i) if i > 0 => (&name[..i], &name[i..]),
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
}
