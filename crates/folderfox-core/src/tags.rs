//! Colored tags assigned to files and folders (persisted as JSON).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagDef {
    pub id: String,
    pub name: String,
    /// RGB hex without `#`, e.g. `"ef4444"`.
    pub color: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TagStore {
    pub defs: Vec<TagDef>,
    /// Normalized path key -> list of tag IDs.
    pub files: BTreeMap<String, Vec<String>>,
}

impl Default for TagStore {
    fn default() -> Self {
        Self {
            defs: vec![
                TagDef { id: "red".into(), name: "Важное".into(), color: "ef4444".into() },
                TagDef { id: "orange".into(), name: "В работе".into(), color: "f97316".into() },
                TagDef { id: "yellow".into(), name: "Позже".into(), color: "eab308".into() },
                TagDef { id: "green".into(), name: "Готово".into(), color: "22c55e".into() },
                TagDef { id: "blue".into(), name: "Личное".into(), color: "3b82f6".into() },
                TagDef { id: "purple".into(), name: "Архив".into(), color: "a855f7".into() },
            ],
            files: BTreeMap::new(),
        }
    }
}

impl TagStore {
    pub fn key(path: &Path) -> String {
        #[cfg(windows)]
        {
            path.to_string_lossy().replace('/', "\\").to_lowercase()
        }
        #[cfg(not(windows))]
        {
            path.to_string_lossy().into_owned()
        }
    }

    pub fn tags_of(&self, path: &Path) -> Vec<&TagDef> {
        let Some(ids) = self.files.get(&Self::key(path)) else {
            return Vec::new();
        };
        ids.iter()
            .filter_map(|id| self.defs.iter().find(|d| d.id == *id))
            .collect()
    }

    pub fn has_tag(&self, path: &Path, tag_id: &str) -> bool {
        self.files
            .get(&Self::key(path))
            .is_some_and(|v| v.iter().any(|x| x == tag_id))
    }

    pub fn toggle(&mut self, path: &Path, tag_id: &str) -> bool {
        let k = Self::key(path);
        let list = self.files.entry(k.clone()).or_default();
        if let Some(pos) = list.iter().position(|x| x == tag_id) {
            list.remove(pos);
            if list.is_empty() {
                self.files.remove(&k);
            }
            false
        } else {
            list.push(tag_id.to_string());
            true
        }
    }

    /// Sort key for a path: lowest definition index of its tags (`usize::MAX` if untagged).
    pub fn sort_rank(&self, path: &Path) -> usize {
        let Some(ids) = self.files.get(&Self::key(path)) else {
            return usize::MAX;
        };
        ids.iter()
            .filter_map(|id| self.defs.iter().position(|d| d.id == *id))
            .min()
            .unwrap_or(usize::MAX)
    }

    /// Number of tagged paths per tag id.
    pub fn counts(&self) -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        for ids in self.files.values() {
            for id in ids {
                *out.entry(id.clone()).or_insert(0) += 1;
            }
        }
        out
    }

    /// Evaluates a parsed `tag:` query against `path`: tag tokens match by id
    /// or by name (case-insensitive), plain terms go through `text_matches`.
    pub fn query_matches(&self, path: &Path, query: &TagQuery, text_matches: &dyn Fn(&str) -> bool) -> bool {
        let ids = self.files.get(&Self::key(path)).map(Vec::as_slice).unwrap_or(&[]);
        let tag_matches = |token: &str| -> bool {
            let token = token.to_lowercase();
            ids.iter().any(|id| {
                if id.to_lowercase() == token {
                    return true;
                }
                self.defs
                    .iter()
                    .any(|d| d.id == *id && (d.id.to_lowercase() == token || d.name.to_lowercase() == token))
            })
        };
        query.matches(&tag_matches, text_matches)
    }

    /// Moves the tags of `from` to `to`; for a folder, every tagged path below
    /// it is re-rooted too. Returns true if anything changed.
    pub fn rename_path(&mut self, from: &Path, to: &Path) -> bool {
        let old = Self::key(from);
        let new = Self::key(to);
        if old == new {
            return false;
        }
        let sep = if cfg!(windows) { '\\' } else { '/' };
        let prefix = format!("{}{sep}", old.trim_end_matches(sep));
        let new_prefix = format!("{}{sep}", new.trim_end_matches(sep));
        let children: Vec<String> = self.files.range(prefix.clone()..).take_while(|(k, _)| k.starts_with(&prefix)).map(|(k, _)| k.clone()).collect();
        let mut changed = false;
        if let Some(v) = self.files.remove(&old) {
            self.files.insert(new, v);
            changed = true;
        }
        for k in children {
            if let Some(v) = self.files.remove(&k)
                && let Some(rest) = k.strip_prefix(&prefix)
            {
                self.files.insert(format!("{new_prefix}{rest}"), v);
                changed = true;
            }
        }
        changed
    }
}

/// A node of a parsed `tag:` filter query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryNode {
    /// `tag:<id or name>` (lowercased).
    Tag(String),
    /// A regular file-name filter term.
    Text(String),
    And(Box<QueryNode>, Box<QueryNode>),
    Or(Box<QueryNode>, Box<QueryNode>),
    Not(Box<QueryNode>),
    /// An invalid query: matches nothing.
    Never,
}

impl QueryNode {
    pub fn eval(&self, tag_matches: &dyn Fn(&str) -> bool, text_matches: &dyn Fn(&str) -> bool) -> bool {
        match self {
            QueryNode::Tag(t) => tag_matches(t),
            QueryNode::Text(t) => text_matches(t),
            QueryNode::And(a, b) => a.eval(tag_matches, text_matches) && b.eval(tag_matches, text_matches),
            QueryNode::Or(a, b) => a.eval(tag_matches, text_matches) || b.eval(tag_matches, text_matches),
            QueryNode::Not(a) => !a.eval(tag_matches, text_matches),
            QueryNode::Never => false,
        }
    }

    fn collect_text(&self, out: &mut Vec<String>) {
        match self {
            QueryNode::Text(t) => out.push(t.clone()),
            QueryNode::And(a, b) | QueryNode::Or(a, b) => {
                a.collect_text(out);
                b.collect_text(out);
            }
            QueryNode::Not(a) => a.collect_text(out),
            QueryNode::Tag(_) | QueryNode::Never => {}
        }
    }

    fn collect_tags(&self, out: &mut Vec<String>) {
        match self {
            QueryNode::Tag(t) => out.push(t.clone()),
            QueryNode::And(a, b) | QueryNode::Or(a, b) => {
                a.collect_tags(out);
                b.collect_tags(out);
            }
            QueryNode::Not(a) => a.collect_tags(out),
            QueryNode::Text(_) | QueryNode::Never => {}
        }
    }
}

/// A parsed filter containing at least one `tag:` / `-tag:` token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagQuery {
    pub root: QueryNode,
}

impl TagQuery {
    /// Parses a filter string. Returns `None` when it has no `tag:` token, so
    /// the caller can keep the exact old plain-filter behaviour.
    pub fn parse(input: &str) -> Option<TagQuery> {
        let (tokens, uses_tag) = tokenize_query(input);
        if !uses_tag {
            return None;
        }
        let mut parser = QueryParser { tokens, pos: 0 };
        let root = parser.parse_or().ok().filter(|_| parser.pos == parser.tokens.len()).unwrap_or(QueryNode::Never);
        Some(TagQuery { root })
    }

    pub fn matches(&self, tag_matches: &dyn Fn(&str) -> bool, text_matches: &dyn Fn(&str) -> bool) -> bool {
        self.root.eval(tag_matches, text_matches)
    }

    /// Plain (non-tag) terms used by the query.
    pub fn text_terms(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.root.collect_text(&mut out);
        out
    }

    /// Tag tokens (lowercased ids or names) used by the query.
    pub fn tag_terms(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.root.collect_tags(&mut out);
        out
    }
}

/// Free-function form of [`TagQuery::parse`].
pub fn parse_tag_query(input: &str) -> Option<TagQuery> {
    TagQuery::parse(input)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum QueryToken {
    LParen,
    RParen,
    And,
    Or,
    Not,
    Tag(String),
    Text(String),
}

fn tokenize_query(input: &str) -> (Vec<QueryToken>, bool) {
    let chars: Vec<char> = input.chars().collect();
    let mut out = Vec::new();
    let mut uses_tag = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '(' {
            out.push(QueryToken::LParen);
            i += 1;
            continue;
        }
        if c == ')' {
            out.push(QueryToken::RParen);
            i += 1;
            continue;
        }
        if (c == '-' || c == '!') && i + 1 < chars.len() && !chars[i + 1].is_whitespace() && chars[i + 1] != ')' {
            out.push(QueryToken::Not);
            i += 1;
            continue;
        }
        let quoted = c == '"' || c == '\'';
        let mut word = String::new();
        if quoted {
            let quote = c;
            i += 1;
            while i < chars.len() && chars[i] != quote {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                }
                word.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
        } else {
            while i < chars.len() && !chars[i].is_whitespace() && chars[i] != '(' && chars[i] != ')' {
                word.push(chars[i]);
                i += 1;
            }
        }
        if word.is_empty() {
            continue;
        }
        if !quoted && word.eq_ignore_ascii_case("AND") {
            out.push(QueryToken::And);
        } else if !quoted && word.eq_ignore_ascii_case("OR") {
            out.push(QueryToken::Or);
        } else if !quoted && word.eq_ignore_ascii_case("NOT") {
            out.push(QueryToken::Not);
        } else {
            let lower = word.to_lowercase();
            if let Some(rest) = lower.strip_prefix("tag:") {
                let rest = rest.trim().trim_matches(['"', '\'']);
                if !rest.is_empty() {
                    uses_tag = true;
                    out.push(QueryToken::Tag(rest.to_string()));
                } else {
                    out.push(QueryToken::Text(lower));
                }
            } else {
                out.push(QueryToken::Text(lower));
            }
        }
    }
    (out, uses_tag)
}

struct QueryParser {
    tokens: Vec<QueryToken>,
    pos: usize,
}

impl QueryParser {
    fn peek(&self) -> Option<&QueryToken> {
        self.tokens.get(self.pos)
    }

    fn parse_or(&mut self) -> Result<QueryNode, ()> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(QueryToken::Or)) {
            self.pos += 1;
            let right = self.parse_and()?;
            left = QueryNode::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<QueryNode, ()> {
        let mut left = self.parse_not()?;
        loop {
            match self.peek() {
                Some(QueryToken::And) => {
                    self.pos += 1;
                    let right = self.parse_not()?;
                    left = QueryNode::And(Box::new(left), Box::new(right));
                }
                Some(QueryToken::Or) | Some(QueryToken::RParen) | None => break,
                // Adjacent terms / parentheses mean AND.
                Some(_) => {
                    let right = self.parse_not()?;
                    left = QueryNode::And(Box::new(left), Box::new(right));
                }
            }
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<QueryNode, ()> {
        if matches!(self.peek(), Some(QueryToken::Not)) {
            self.pos += 1;
            let inner = self.parse_not()?;
            return Ok(QueryNode::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<QueryNode, ()> {
        match self.tokens.get(self.pos).cloned() {
            Some(QueryToken::LParen) => {
                self.pos += 1;
                let node = self.parse_or()?;
                if !matches!(self.peek(), Some(QueryToken::RParen)) {
                    return Err(());
                }
                self.pos += 1;
                Ok(node)
            }
            Some(QueryToken::Tag(t)) => {
                self.pos += 1;
                Ok(QueryNode::Tag(t))
            }
            Some(QueryToken::Text(t)) => {
                self.pos += 1;
                Ok(QueryNode::Text(t))
            }
            _ => Err(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with() -> TagStore {
        let mut store = TagStore::default();
        store.toggle(Path::new("/d/report.pdf"), "red");
        store.toggle(Path::new("/d/work-report.docx"), "red");
        store.toggle(Path::new("/d/notes.txt"), "blue");
        store.toggle(Path::new("/d/old.7z"), "purple");
        store
    }

    fn matches(store: &TagStore, path: &str, filter: &str) -> bool {
        let Some(query) = parse_tag_query(filter) else {
            return false;
        };
        let name = Path::new(path).file_name().unwrap().to_string_lossy().to_lowercase();
        store.query_matches(Path::new(path), &query, &|term| name.contains(&term.to_lowercase()))
    }

    #[test]
    fn tag_by_id_and_name_is_case_insensitive() {
        let store = store_with();
        assert!(matches(&store, "/d/report.pdf", "tag:red"));
        assert!(matches(&store, "/d/report.pdf", "TAG:RED"));
        assert!(!matches(&store, "/d/report.pdf", "tag:blue"));
        // Built-in id "red" has the name "Важное".
        assert!(matches(&store, "/d/report.pdf", "tag:важное"));
        assert!(matches(&store, "/d/report.pdf", "tag:ВАЖНОЕ"));
        assert!(matches(&store, "/d/notes.txt", "tag:личное"));
    }

    #[test]
    fn boolean_operators_combine_tags_and_text() {
        let store = store_with();
        assert!(matches(&store, "/d/work-report.docx", "tag:red AND work"));
        assert!(!matches(&store, "/d/report.pdf", "tag:red AND work"));
        assert!(matches(&store, "/d/work-report.docx", "tag:red work"));
        assert!(matches(&store, "/d/report.pdf", "tag:red OR tag:blue"));
        assert!(matches(&store, "/d/notes.txt", "tag:red OR tag:blue"));
        assert!(!matches(&store, "/d/old.7z", "tag:red OR tag:blue"));
        assert!(matches(&store, "/d/report.pdf", "NOT tag:blue"));
        assert!(!matches(&store, "/d/notes.txt", "NOT tag:blue"));
        assert!(matches(&store, "/d/old.7z", "-tag:blue"));
        assert!(!matches(&store, "/d/notes.txt", "-tag:blue"));
        assert!(matches(&store, "/d/work-report.docx", "(tag:red OR tag:blue) AND work"));
        // AND binds tighter than OR.
        assert!(matches(&store, "/d/notes.txt", "tag:blue OR tag:red AND work"));
        assert!(matches(&store, "/d/work-report.docx", "tag:blue OR tag:red AND work"));
        assert!(!matches(&store, "/d/report.pdf", "tag:blue OR tag:red AND work"));
    }

    #[test]
    fn plain_queries_are_not_tag_queries() {
        assert!(parse_tag_query("report").is_none());
        assert!(parse_tag_query("*.pdf").is_none());
        assert!(parse_tag_query("/re.*/").is_none());
        assert!(parse_tag_query("").is_none());
        let q = parse_tag_query("tag:red AND work").unwrap();
        assert_eq!(q.tag_terms(), vec!["red"]);
        assert_eq!(q.text_terms(), vec!["work"]);
        let bang = parse_tag_query("(tag:red OR !tag:blue)").unwrap();
        let store = store_with();
        assert!(store.query_matches(Path::new("/d/report.pdf"), &bang, &|_| true));
        assert!(!store.query_matches(Path::new("/d/notes.txt"), &bang, &|_| true));
        assert!(store.query_matches(Path::new("/d/old.7z"), &bang, &|_| true));
    }

    #[test]
    fn counts_tagged_paths_per_definition() {
        let store = store_with();
        let counts = store.counts();
        assert_eq!(counts.get("red"), Some(&2));
        assert_eq!(counts.get("blue"), Some(&1));
        assert_eq!(counts.get("purple"), Some(&1));
        assert_eq!(counts.get("green"), None);
    }

    #[test]
    fn toggle_and_rank_tags() {
        let mut store = TagStore::default();
        let p = Path::new("/tmp/report.pdf");
        assert_eq!(store.sort_rank(p), usize::MAX);
        assert!(store.toggle(p, "green"));
        assert!(store.has_tag(p, "green"));
        assert_eq!(store.sort_rank(p), 3);
        assert!(!store.toggle(p, "green"));
        assert!(!store.has_tag(p, "green"));
    }

    #[test]
    fn rename_path_moves_file_and_folder_children() {
        let mut store = TagStore::default();
        store.toggle(Path::new("/d/a.txt"), "red");
        store.toggle(Path::new("/d/dir"), "blue");
        store.toggle(Path::new("/d/dir/x/y.txt"), "green");
        store.toggle(Path::new("/d/dir2/z.txt"), "green");
        assert!(store.rename_path(Path::new("/d/a.txt"), Path::new("/d/b.txt")));
        assert!(store.has_tag(Path::new("/d/b.txt"), "red"));
        assert!(!store.has_tag(Path::new("/d/a.txt"), "red"));
        assert!(store.rename_path(Path::new("/d/dir"), Path::new("/e/moved")));
        assert!(store.has_tag(Path::new("/e/moved"), "blue"));
        assert!(store.has_tag(Path::new("/e/moved/x/y.txt"), "green"));
        // A sibling that merely shares the name prefix is untouched.
        assert!(store.has_tag(Path::new("/d/dir2/z.txt"), "green"));
        assert!(!store.rename_path(Path::new("/nope"), Path::new("/nope2")));
    }
}
