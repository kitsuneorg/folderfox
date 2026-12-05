//! Custom per-extension "Open with" rules inside FolderFox (overriding the OS
//! default handler only when opening files from FolderFox).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenRule {
    pub label: String,
    pub program: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenRules {
    /// Lowercase extension without leading dot -> ordered list of preferred apps
    /// (index 0 = double-click default inside FolderFox).
    pub by_ext: BTreeMap<String, Vec<OpenRule>>,
}

impl OpenRules {
    pub fn default_for(&self, ext: &str) -> Option<&OpenRule> {
        let k = ext.trim_start_matches('.').to_ascii_lowercase();
        self.by_ext.get(&k)?.first()
    }

    pub fn list_for(&self, ext: &str) -> &[OpenRule] {
        let k = ext.trim_start_matches('.').to_ascii_lowercase();
        self.by_ext.get(&k).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn add(&mut self, ext: &str, rule: OpenRule) {
        let k = ext.trim_start_matches('.').to_ascii_lowercase();
        if k.is_empty() {
            return;
        }
        let list = self.by_ext.entry(k).or_default();
        list.retain(|r| r.program != rule.program);
        list.insert(0, rule);
    }

    pub fn remove(&mut self, ext: &str, program: &PathBuf) {
        let k = ext.trim_start_matches('.').to_ascii_lowercase();
        if let Some(list) = self.by_ext.get_mut(&k) {
            list.retain(|r| &r.program != program);
            if list.is_empty() {
                self.by_ext.remove(&k);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_lookup_normalizes_extension() {
        let mut rules = OpenRules::default();
        rules.add(".RS", OpenRule { label: "Zed".into(), program: PathBuf::from("zed"), args: vec![] });
        assert_eq!(rules.default_for("rs").unwrap().label, "Zed");
        assert_eq!(rules.default_for(".Rs").unwrap().label, "Zed");
    }
}
