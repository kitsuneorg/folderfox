//! Smart Collections — saved dynamic filter queries without physical file
//! movement (`FEN-031.4`).

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmartCollection {
    pub id: String,
    pub name: String,
    /// Case-insensitive substring or simple wildcard filter on filename.
    pub name_contains: Option<String>,
    /// Allowed lowercase extensions without leading dot (e.g. `["png", "jpg"]`).
    pub extensions: Vec<String>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// All listed tags must be present on the file.
    pub required_tags: Vec<String>,
    /// True if backing index/source was incomplete or disconnected during evaluation.
    #[serde(skip)]
    pub stale: bool,
}

#[derive(Clone, Debug)]
pub struct CollectionItem<'a> {
    pub name_lower: &'a str,
    pub ext_lower: &'a str,
    pub size: u64,
    pub tags: &'a [String],
}

impl SmartCollection {
    pub fn matches(&self, item: &CollectionItem<'_>) -> bool {
        if let Some(ref q) = self.name_contains {
            let needle = q.trim().to_lowercase();
            if !needle.is_empty() && !item.name_lower.contains(&needle) {
                return false;
            }
        }
        if !self.extensions.is_empty()
            && !self.extensions.iter().any(|e| e.eq_ignore_ascii_case(item.ext_lower))
        {
            return false;
        }
        if let Some(min) = self.min_size
            && item.size < min
        {
            return false;
        }
        if let Some(max) = self.max_size
            && item.size > max
        {
            return false;
        }
        self.required_tags.is_empty()
            || self
                .required_tags
                .iter()
                .all(|req| item.tags.iter().any(|t| t.eq_ignore_ascii_case(req)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_extension_size_and_tag_predicates() {
        let col = SmartCollection {
            id: "big-imgs".into(),
            name: "Large Images".into(),
            name_contains: Some("shot".into()),
            extensions: vec!["png".into(), "webp".into()],
            min_size: Some(1024),
            max_size: Some(10_000_000),
            required_tags: vec!["work".into()],
            stale: false,
        };
        let tags = vec!["work".to_string(), "ui".to_string()];
        assert!(col.matches(&CollectionItem {
            name_lower: "screenshot_01.png",
            ext_lower: "png",
            size: 50_000,
            tags: &tags,
        }));
        assert!(!col.matches(&CollectionItem {
            name_lower: "screenshot_01.jpg",
            ext_lower: "jpg",
            size: 50_000,
            tags: &tags,
        }));
        assert!(!col.matches(&CollectionItem {
            name_lower: "screenshot_01.png",
            ext_lower: "png",
            size: 500,
            tags: &tags,
        }));
    }
}
