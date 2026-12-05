//! Address-bar commands (Explorer-style `cmd`, `wt`, `powershell`, `code .`):
//! pure parsing and classification rules.
//!
//! Priority rule: a path / drive / URI / alias / existing child in the current
//! folder ALWAYS wins; only when the input is not a place is the first token
//! interpreted as a command to spawn in the current directory.

use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCommand {
    pub program: String,
    pub args: Vec<String>,
}

/// True if `text` looks like a path, URI, shell namespace, drive, or alias
/// rather than a bare command.
pub fn looks_like_place(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    if t.starts_with('@')
        || t.starts_with('/')
        || t.starts_with('\\')
        || t.starts_with('~')
        || t.starts_with("::")
        || t.starts_with('.')
    {
        return true;
    }
    let low = t.to_ascii_lowercase();
    if low.starts_with("shell:")
        || low.starts_with("folderfox:")
        || low.contains("://")
    {
        return true;
    }
    // Windows drive letter: "C:" or "C:\..."
    let bytes = t.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    // Contains path separators before any whitespace.
    let first = t.split_whitespace().next().unwrap_or("");
    first.contains('\\') || first.contains('/')
}

/// Splits a command line respecting double quotes (`code "my file.rs"`).
pub fn split_command(text: &str) -> Option<ParsedCommand> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in text.trim().chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    let mut it = tokens.into_iter();
    let program = it.next()?;
    Some(ParsedCommand {
        program,
        args: it.collect(),
    })
}

/// Decides whether `input` typed in `current_dir` should be treated as a
/// command rather than navigation. `child_exists` checks if a file or folder of
/// that exact name exists in `current_dir` (without doing I/O here).
pub fn parse_if_command(
    input: &str,
    current_dir: &Path,
    child_exists: impl Fn(&Path) -> bool,
) -> Option<ParsedCommand> {
    let t = input.trim();
    if t.is_empty() || looks_like_place(t) {
        return None;
    }
    if child_exists(&current_dir.join(t)) {
        return None;
    }
    split_command(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_places_and_commands() {
        let cwd = Path::new("/tmp/project");
        assert!(parse_if_command("C:\\Users", cwd, |_| false).is_none());
        assert!(parse_if_command("\\\\nas\\share", cwd, |_| false).is_none());
        assert!(parse_if_command("@work", cwd, |_| false).is_none());
        assert!(parse_if_command("smb://server/share", cwd, |_| false).is_none());
        // Existing subfolder named "cmd" wins over running cmd.exe.
        assert!(parse_if_command("cmd", cwd, |p| p.ends_with("cmd")).is_none());

        let cmd = parse_if_command("code \"my dir\" --reuse-window", cwd, |_| false).unwrap();
        assert_eq!(cmd.program, "code");
        assert_eq!(cmd.args, vec!["my dir", "--reuse-window"]);
    }
}
