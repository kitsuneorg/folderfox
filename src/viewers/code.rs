//! Syntax highlighting for the text preview, delegated out-of-process to
//! `folderfox-preview-worker` (`syntect` + `two-face`, `FEN-011`).

use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A coloured run of the text: byte range, RGB, bold, italic.
pub type Span = (Range<usize>, [u8; 3], bool, bool);

/// Limits for syntax highlighting one diff: each fragment and the number of
/// worker calls per installed diff highlighter (the render slot is shared
/// with the preview pane).
pub const DIFF_MAX_BYTES: usize = 96 * 1024;
pub const DIFF_MAX_LINES: usize = 2_000;
pub const DIFF_MAX_CALLS: usize = 64;

/// Coloured runs for `text`, or `None` when the language is unknown or the
/// preview worker is unavailable (shown plain then).
pub fn highlight(text: &str, name: &str, ext: &str, dark: bool) -> Option<Vec<Span>> {
    let spans = crate::preview_client::code_highlight(text, name, ext, dark)?;
    Some(
        spans
            .into_iter()
            .filter(|&(start, end, ..)| {
                start <= end
                    && end <= text.len()
                    && text.is_char_boundary(start)
                    && text.is_char_boundary(end)
            })
            .map(|(start, end, rgb, bold, italic)| (start..end, rgb, bold, italic))
            .collect(),
    )
}

/// A representative file name for a gpui-component language name, so the
/// worker's syntect lookup finds the same language through name or extension.
fn language_file(language: &str) -> Option<&'static str> {
    let language = language.trim().to_ascii_lowercase();
    Some(match language.as_str() {
        "" | "text" | "plain" | "plaintext" | "txt" => return None,
        "rust" | "rs" => "main.rs",
        "javascript" | "js" | "jsx" | "mjs" | "cjs" => "main.js",
        "typescript" | "ts" | "tsx" | "mts" | "cts" => "main.ts",
        "cpp" | "c++" | "cxx" | "hpp" => "main.cpp",
        "c" | "h" => "main.c",
        "csharp" | "cs" => "main.cs",
        "python" | "py" | "pyi" => "main.py",
        "ruby" | "rb" => "main.rb",
        "go" => "main.go",
        "java" => "Main.java",
        "kotlin" | "kt" | "kts" => "Main.kt",
        "lua" => "main.lua",
        "php" => "index.php",
        "swift" => "main.swift",
        "scala" => "main.scala",
        "sql" => "main.sql",
        "html" | "htm" => "index.html",
        "css" | "scss" => "style.css",
        "less" => "style.less",
        "json" | "jsonc" | "json5" => "file.json",
        "yaml" | "yml" => "file.yaml",
        "toml" => "file.toml",
        "xml" => "file.xml",
        "markdown" | "md" | "mdx" => "file.md",
        "bash" | "sh" | "shell" | "zsh" => "script.sh",
        "fish" => "script.fish",
        "powershell" | "ps1" => "script.ps1",
        "bat" | "cmd" | "batch" => "script.bat",
        "dockerfile" | "docker" => "Dockerfile",
        "make" | "makefile" => "Makefile",
        "cmake" => "CMakeLists.txt",
        "diff" | "patch" => "file.diff",
        "graphql" | "gql" => "file.graphql",
        "protobuf" | "proto" => "file.proto",
        "elixir" | "ex" | "exs" => "file.ex",
        "erlang" | "erl" => "main.erl",
        "haskell" | "hs" => "Main.hs",
        "ocaml" | "ml" => "main.ml",
        "perl" | "pl" => "script.pl",
        "clojure" | "clj" => "main.clj",
        "groovy" => "main.groovy",
        "dart" => "main.dart",
        "zig" => "main.zig",
        "r" => "script.r",
        "latex" | "tex" => "file.tex",
        "ini" | "conf" => "file.ini",
        "nginx" => "nginx.conf",
        "svelte" => "App.svelte",
        "vue" => "App.vue",
        "astro" => "page.astro",
        "erb" => "file.erb",
        "ejs" => "file.ejs",
        _ => return None,
    })
}

/// Syntax spans for a fragment of `language`, as named by gpui-component's
/// diff language detection (for example `rust` or `javascript`). Returns an
/// empty list when the language is unknown or the worker is unavailable.
pub fn highlight_language(text: &str, language: &str, dark: bool) -> Vec<Span> {
    let Some(file) = language_file(language) else {
        return Vec::new();
    };
    let (name, ext) = match file.rsplit_once('.') {
        Some((_, ext)) => (file, ext),
        None => (file, ""),
    };
    highlight(text, name, ext, dark).unwrap_or_default()
}

/// Syntax spans for one side of one diff hunk with size, line and call-budget
/// limits so a large patch does not flood the shared preview worker slot.
/// Returns an empty list once the fragment is too large or the budget is spent.
pub fn highlight_language_fragment(
    text: &str,
    language: &str,
    dark: bool,
    budget: &AtomicUsize,
) -> Vec<Span> {
    if language.is_empty() || language.eq_ignore_ascii_case("text") {
        return Vec::new();
    }
    if text.len() > DIFF_MAX_BYTES
        || text.bytes().filter(|&b| b == b'\n').take(DIFF_MAX_LINES + 1).count() > DIFF_MAX_LINES
    {
        return Vec::new();
    }
    loop {
        let left = budget.load(Ordering::Relaxed);
        if left == 0 {
            return Vec::new();
        }
        if budget
            .compare_exchange_weak(left, left - 1, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            break;
        }
    }
    highlight_language(text, language, dark)
}
