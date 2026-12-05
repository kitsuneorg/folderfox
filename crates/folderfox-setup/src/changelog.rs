//! Extracts one version's section from a "Keep a Changelog"-style file.
//!
//! Shared with `build.rs` (`#[path]`), which embeds the sections of the
//! current version at compile time.

/// A release section: the date from the heading (when given) and the body.
#[derive(Debug, PartialEq, Eq)]
pub struct Section {
    pub date: Option<String>,
    pub body: String,
}

/// The `## [<version>]` section of `md`: everything up to the next `## `
/// heading, trimmed. `None` when the version has no section or it is empty.
pub fn extract_section(md: &str, version: &str) -> Option<Section> {
    let marker = format!("## [{version}]");
    let mut lines = md.lines();
    let heading = lines.by_ref().find(|l| l.trim_end().starts_with(&marker))?;
    let rest = heading.trim_end()[marker.len()..].trim();
    let date = rest.strip_prefix('-').map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
    let mut body = String::new();
    for line in lines {
        if line.starts_with("## ") {
            break;
        }
        body.push_str(line);
        body.push('\n');
    }
    let body = body.trim().to_string();
    (!body.is_empty()).then_some(Section { date, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MD: &str = "# Changelog\n\nintro\n\n## [1.2.0] - 2026-01-02\n\n> note\n\n- **A**: one\n- B\n\n## [1.1.0] - 2025-12-01\n\n- old\n";

    #[test]
    fn takes_the_section_of_the_version() {
        let s = extract_section(MD, "1.2.0").unwrap();
        assert_eq!(s.date.as_deref(), Some("2026-01-02"));
        assert_eq!(s.body, "> note\n\n- **A**: one\n- B");
    }

    #[test]
    fn last_section_runs_to_the_end() {
        let s = extract_section(MD, "1.1.0").unwrap();
        assert_eq!(s.body, "- old");
    }

    #[test]
    fn missing_or_empty_is_none() {
        assert!(extract_section(MD, "9.9.9").is_none());
        assert!(extract_section("## [1.0.0]\n## [0.9.0]\n- x\n", "1.0.0").is_none());
    }

    #[test]
    fn prerelease_versions_match_exactly() {
        let md = "## [1.0.0-dev.2] - 2026-02-02\n- a\n## [1.0.0-dev.1]\n- b\n";
        assert_eq!(extract_section(md, "1.0.0-dev.1").unwrap().date, None);
        assert!(extract_section(md, "1.0.0").is_none());
    }
}
