//! Rule-based Folder Organizer (pure planning + safety checks, zero I/O).
//!
//! Safety guarantees enforced here:
//! - Never overwrites an existing destination file (auto-numbers collisions).
//! - Never permanently deletes (only moves, renames, or sends to Trash/Recycle).
//! - Never touches partial downloads (`.crdownload`, `.part`, `.tmp`, `.opdownload`).
//! - Refuses to watch protected system directories.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::transfer::numbered_name;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Condition {
    ExtIn(Vec<String>),
    NameContains(String),
    NameRegex(String),
    MinSize(u64),
    MaxSize(u64),
    OlderThanDays(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    /// Move into a fixed directory or template (`{ext}`, `{year}`, `{month}`).
    MoveTo(String),
    /// Rename using template (`{name}`, `{ext}`, `{year}`, `{month}`).
    Rename(String),
    /// Move to Recycle Bin / Trash.
    Trash,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub folder: PathBuf,
    #[serde(default)]
    pub auto_watch: bool,
    pub conditions: Vec<Condition>,
    pub action: Action,
}

#[derive(Clone, Debug)]
pub struct FileFact {
    pub path: PathBuf,
    pub name: String,
    pub ext: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub year: i32,
    pub month: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepKind {
    Move(PathBuf),
    Rename(PathBuf),
    Trash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedStep {
    pub rule_name: String,
    pub src: PathBuf,
    pub kind: StepKind,
}

/// Extensions of files actively being downloaded by browsers/download managers.
pub fn is_partial_download(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    [".crdownload", ".part", ".tmp", ".download", ".opdownload", ".!ut", ".!qb"]
        .iter()
        .any(|s| low.ends_with(s))
}

fn normalize_path_str(p: &Path) -> String {
    let s = p.to_string_lossy().to_lowercase().replace('/', "\\");
    s.trim_end_matches('\\').to_string()
}

/// Refuses system directories where automatic organization would be dangerous:
/// drive/filesystem roots, the Windows directory, Program Files and ProgramData
/// on any drive, the usual Unix system trees, and the home directory itself.
pub fn is_protected_dir(dir: &Path) -> bool {
    let norm = normalize_path_str(dir);
    // Drop a drive prefix so `D:\Windows` is treated like `C:\Windows`.
    let rest = norm
        .strip_prefix(|c: char| c.is_ascii_alphabetic())
        .and_then(|after| after.strip_prefix(':'))
        .unwrap_or(&norm);
    if rest.is_empty() {
        return true;
    }
    const FORBIDDEN_PREFIXES: &[&str] = &[
        "\\windows",
        "\\program files",
        "\\program files (x86)",
        "\\programdata",
        "\\$recycle.bin",
        "\\system volume information",
        "\\bin",
        "\\sbin",
        "\\usr",
        "\\etc",
        "\\lib",
        "\\lib32",
        "\\lib64",
        "\\boot",
        "\\sys",
        "\\proc",
        "\\dev",
        "\\var",
    ];
    let under = |p: &str, base: &str| p == base || p.starts_with(&format!("{base}\\"));
    if FORBIDDEN_PREFIXES.iter().any(|p| under(rest, p)) {
        return true;
    }
    for var in ["SystemRoot", "windir", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData"] {
        if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            let v = normalize_path_str(Path::new(&v));
            if !v.is_empty() && under(&norm, &v) {
                return true;
            }
        }
    }
    for var in ["HOME", "USERPROFILE"] {
        if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            let v = normalize_path_str(Path::new(&v));
            if !v.is_empty() && norm == v {
                return true;
            }
        }
    }
    false
}

/// True when `dst` (final destination path of a Move/Rename step) is safe:
/// no `..` components and its parent directory is not protected.
pub fn is_safe_destination(dst: &Path) -> bool {
    if dst.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return false;
    }
    dst.parent().is_some_and(|p| !is_protected_dir(p))
}

impl Rule {
    pub fn matches(&self, f: &FileFact, now: SystemTime) -> bool {
        if !self.enabled || f.is_dir || is_partial_download(&f.name) {
            return false;
        }
        self.conditions.iter().all(|c| match c {
            Condition::ExtIn(exts) => exts
                .iter()
                .any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&f.ext)),
            Condition::NameContains(sub) => {
                f.name.to_lowercase().contains(&sub.to_lowercase())
            }
            Condition::NameRegex(pat) => regex::Regex::new(pat)
                .map(|re| re.is_match(&f.name))
                .unwrap_or(false),
            Condition::MinSize(min) => f.size >= *min,
            Condition::MaxSize(max) => f.size <= *max,
            Condition::OlderThanDays(days) => f
                .modified
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age >= Duration::from_secs(days.saturating_mul(86_400))),
        })
    }
}

fn expand_template(tpl: &str, f: &FileFact) -> String {
    let stem = match f.name.rfind('.') {
        Some(i) if i > 0 => f.name.split_at(i).0,
        _ => &f.name,
    };
    tpl.replace("{name}", stem)
        .replace("{ext}", &f.ext)
        .replace("{year}", &format!("{:04}", f.year))
        .replace("{month}", &format!("{:02}", f.month))
}

/// Computes a non-overwriting dry-run plan for `rules` over `files`.
pub fn build_plan(
    rules: &[Rule],
    files: &[FileFact],
    now: SystemTime,
    exists_on_disk: impl Fn(&Path) -> bool,
) -> Vec<PlannedStep> {
    let mut steps = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();

    for f in files {
        let Some(rule) = rules.iter().find(|r| r.matches(f, now)) else {
            continue;
        };
        let parent = f.path.parent().unwrap_or(Path::new(""));
        match &rule.action {
            Action::Trash => {
                steps.push(PlannedStep {
                    rule_name: rule.name.clone(),
                    src: f.path.clone(),
                    kind: StepKind::Trash,
                });
            }
            Action::MoveTo(tpl) => {
                let rel = expand_template(tpl, f);
                if rel.split(['/', '\\']).any(|c| c == "..") {
                    continue;
                }
                let target_dir = if Path::new(&rel).is_absolute() {
                    PathBuf::from(rel)
                } else {
                    parent.join(rel)
                };
                if is_protected_dir(&target_dir) {
                    continue;
                }
                let Some(dst) = pick_free(&target_dir, &f.name, &exists_on_disk, &mut taken) else {
                    continue;
                };
                if dst != f.path {
                    steps.push(PlannedStep {
                        rule_name: rule.name.clone(),
                        src: f.path.clone(),
                        kind: StepKind::Move(dst),
                    });
                }
            }
            Action::Rename(tpl) => {
                let new_name = expand_template(tpl, f);
                if new_name.is_empty() || new_name.contains(['/', '\\']) || new_name == ".." || new_name == "." {
                    continue;
                }
                let Some(dst) = pick_free(parent, &new_name, &exists_on_disk, &mut taken) else {
                    continue;
                };
                if dst != f.path {
                    steps.push(PlannedStep {
                        rule_name: rule.name.clone(),
                        src: f.path.clone(),
                        kind: StepKind::Rename(dst),
                    });
                }
            }
        }
    }
    steps
}

/// Picks a free `dir/name` (auto-numbered); `None` after too many collisions.
fn pick_free(
    dir: &Path,
    name: &str,
    exists_on_disk: &impl Fn(&Path) -> bool,
    taken: &mut HashSet<String>,
) -> Option<PathBuf> {
    let is_taken = |c: &Path, taken: &HashSet<String>| {
        taken.contains(&c.to_string_lossy().to_lowercase()) || exists_on_disk(c)
    };
    let mut candidate = dir.join(name);
    let mut n = 2u32;
    while is_taken(&candidate, taken) {
        if n > 10_000 {
            return None;
        }
        candidate = dir.join(numbered_name(name, false, n));
        n += 1;
    }
    taken.insert(candidate.to_string_lossy().to_lowercase());
    Some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn organizer_skips_partial_downloads_and_avoids_overwrites() {
        let dl = PathBuf::from("downloads");
        let rule = Rule {
            id: "1".into(),
            name: "Images by year".into(),
            enabled: true,
            folder: dl.clone(),
            auto_watch: false,
            conditions: vec![Condition::ExtIn(vec!["jpg".into(), "png".into()])],
            action: Action::MoveTo("Images/{year}".into()),
        };
        let files = vec![
            FileFact {
                path: dl.join("a.jpg"),
                name: "a.jpg".into(),
                ext: "jpg".into(),
                is_dir: false,
                size: 100,
                modified: None,
                year: 2026,
                month: 11,
            },
            FileFact {
                path: dl.join("b.jpg.crdownload"),
                name: "b.jpg.crdownload".into(),
                ext: "crdownload".into(),
                is_dir: false,
                size: 100,
                modified: None,
                year: 2026,
                month: 11,
            },
        ];
        let steps = build_plan(&[rule], &files, SystemTime::now(), |p| {
            p.ends_with("a.jpg")
        });
        assert_eq!(steps.len(), 1);
        assert_eq!(
            steps[0].kind,
            StepKind::Move(dl.join("Images/2026").join("a (2).jpg"))
        );
        assert!(is_protected_dir(Path::new("C:\\Windows\\System32")));
        assert!(!is_protected_dir(Path::new("C:\\Users\\test\\Downloads")));
    }

    fn fact(dir: &Path, name: &str, ext: &str) -> FileFact {
        FileFact {
            path: dir.join(name),
            name: name.into(),
            ext: ext.into(),
            is_dir: false,
            size: 1,
            modified: None,
            year: 2026,
            month: 1,
        }
    }

    fn move_rule(tpl: &str) -> Rule {
        Rule {
            id: "1".into(),
            name: "r".into(),
            enabled: true,
            folder: PathBuf::from("dl"),
            auto_watch: false,
            conditions: vec![Condition::ExtIn(vec!["jpg".into()])],
            action: Action::MoveTo(tpl.into()),
        }
    }

    #[test]
    fn protected_dirs_cover_unix_and_any_drive() {
        for p in ["/", "/usr/share", "/etc", "/var/lib", "/boot", "D:\\Windows\\Temp", "E:\\Program Files\\x", "D:\\"] {
            assert!(is_protected_dir(Path::new(p)), "{p}");
        }
        for p in ["/home/someone/Downloads", "/tmp/x", "D:\\Users\\a\\Downloads"] {
            assert!(!is_protected_dir(Path::new(p)), "{p}");
        }
        if let Some(h) = std::env::var_os("HOME").filter(|h| h.len() > 1) {
            assert!(is_protected_dir(Path::new(&h)));
            assert!(!is_protected_dir(&Path::new(&h).join("Downloads")));
        }
    }

    #[test]
    fn destinations_with_dotdot_or_protected_are_dropped() {
        let dl = PathBuf::from("/tmp/folderfox-org-nonexistent/dl");
        let files = [fact(&dl, "a.jpg", "jpg")];
        for tpl in ["../escape", "x/../../y", "/etc/cron.d", "/usr/local", "/"] {
            let steps = build_plan(&[move_rule(tpl)], &files, SystemTime::now(), |_| false);
            assert!(steps.is_empty(), "{tpl} -> {steps:?}");
        }
        let ok = build_plan(&[move_rule("Images")], &files, SystemTime::now(), |_| false);
        assert_eq!(ok.len(), 1);
        assert!(is_safe_destination(&dl.join("Images/a.jpg")));
        assert!(!is_safe_destination(&dl.join("../a.jpg")));
        assert!(!is_safe_destination(Path::new("/etc/a.jpg")));
    }

    #[test]
    fn pick_free_gives_up_instead_of_returning_taken_name() {
        let mut taken = HashSet::new();
        assert!(pick_free(Path::new("d"), "a.jpg", &|_| true, &mut taken).is_none());
        let steps = build_plan(
            &[move_rule("Images")],
            &[fact(Path::new("/tmp/zz"), "a.jpg", "jpg")],
            SystemTime::now(),
            |_| true,
        );
        assert!(steps.is_empty());
    }
}
