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

    #[test]
    fn place_detection_covers_empty_schemes_and_drive_forms() {
        for text in [
            "",
            "   ",
            "/",
            "/tmp",
            "\\server",
            "C:",
            "C:\\x",
            "c:relative",
            "~",
            "~/a",
            ".",
            "..",
            "./x",
            "@alias",
            "::drv",
            "SHELL:Apps",
            "folderfox://open",
            "https://example.com",
            "foo/bar",
        ] {
            assert!(looks_like_place(text), "{text:?}");
        }
        for text in ["cmd", "  code .  ", "git status", "why shell:foo", "a-b_c"] {
            assert!(!looks_like_place(text), "{text:?}");
        }
    }

    #[test]
    fn split_command_handles_quotes_and_odd_whitespace() {
        assert_eq!(split_command(""), None);
        assert_eq!(split_command("   \t\n "), None);
        assert_eq!(split_command("\"\""), None);

        let cmd = split_command("  \tcode   \"my  file.rs\"\t--reuse-window  ").unwrap();
        assert_eq!(cmd.program, "code");
        assert_eq!(cmd.args, vec!["my  file.rs", "--reuse-window"]);

        let unmatched = split_command("make \"unterminated arg").unwrap();
        assert_eq!(unmatched.program, "make");
        assert_eq!(unmatched.args, vec!["unterminated arg"]);

        let empty_quoted = split_command("cmd \"\" --flag").unwrap();
        assert_eq!(empty_quoted.program, "cmd");
        assert_eq!(empty_quoted.args, vec!["--flag"]);
    }

    #[test]
    fn parse_if_command_checks_existing_child_of_trimmed_input() {
        let cwd = Path::new("/tmp/project");
        assert!(parse_if_command("  \t ", cwd, |_| true).is_none());
        assert!(parse_if_command("  sub/file.txt  ", cwd, |_| false).is_none());
        assert!(parse_if_command("https://example.com", cwd, |_| false).is_none());
        assert!(parse_if_command("cmd", cwd, |_| false).is_some());

        let checked = std::cell::RefCell::new(None);
        let cmd = parse_if_command("  make -j 4  ", cwd, |p| {
            *checked.borrow_mut() = Some(p.to_path_buf());
            false
        })
        .unwrap();
        assert_eq!(checked.into_inner(), Some(cwd.join("make -j 4")));
        assert_eq!(cmd.program, "make");
        assert_eq!(cmd.args, vec!["-j", "4"]);

        assert!(parse_if_command("  make -j 4  ", cwd, |_| true).is_none());
    }
}
