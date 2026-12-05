//! Folder aliases (`@work`, `@proj\src`) resolved in the address bar.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AliasMap {
    /// Lowercase alias name (without `@`) -> target directory path.
    pub aliases: BTreeMap<String, PathBuf>,
}

impl AliasMap {
    pub fn set(&mut self, name: &str, path: PathBuf) {
        let key = normalize_name(name);
        if !key.is_empty() {
            self.aliases.insert(key, path);
        }
    }

    pub fn remove(&mut self, name: &str) -> bool {
        self.aliases.remove(&normalize_name(name)).is_some()
    }

    /// Resolves `@name` or `@name/sub/path` or `@name\sub\path`.
    pub fn resolve(&self, input: &str) -> Option<PathBuf> {
        let rest = input.trim().strip_prefix('@')?;
        let sep = rest.find(['/', '\\']);
        let (alias, tail) = match sep {
            Some(i) => (&rest[..i], Some(rest[i + 1..].trim_start_matches(['/', '\\']))),
            None => (rest, None),
        };
        let base = self.aliases.get(&normalize_name(alias))?;
        match tail {
            Some(t) if !t.is_empty() => Some(base.join(t)),
            _ => Some(base.clone()),
        }
    }
}

fn normalize_name(name: &str) -> String {
    name.trim().trim_start_matches('@').to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_alias_and_subpath() {
        let mut map = AliasMap::default();
        map.set("@Work", PathBuf::from("/home/u/work"));
        assert_eq!(map.resolve("@work"), Some(PathBuf::from("/home/u/work")));
        assert_eq!(
            map.resolve("@WORK/src/main.rs"),
            Some(PathBuf::from("/home/u/work/src/main.rs"))
        );
        assert_eq!(map.resolve("@missing"), None);
    }
}
