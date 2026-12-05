//! Syntect + two-face syntax highlighting inside `folderfox-preview-worker`.

use std::sync::OnceLock;

use folderfox_preview_protocol::CodeSpan;
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};

fn syntaxes() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(two_face::syntax::extra_newlines)
}

fn theme(dark: bool) -> &'static Theme {
    static THEMES: OnceLock<ThemeSet> = OnceLock::new();
    let set = THEMES.get_or_init(ThemeSet::load_defaults);
    let name = if dark { "base16-ocean.dark" } else { "InspiredGitHub" };
    set.themes
        .get(name)
        .or_else(|| set.themes.values().next())
        .expect("syntect ships themes")
}

fn syntax_for<'a>(set: &'a SyntaxSet, name: &str, ext: &str, text: &str) -> Option<&'a SyntaxReference> {
    let lower = name.to_lowercase();
    let by_ext = |e: &str| (!e.is_empty()).then(|| set.find_syntax_by_extension(e)).flatten();
    let special = match lower.as_str() {
        "dockerfile" | "containerfile" => set.find_syntax_by_name("Dockerfile"),
        "makefile" | "gnumakefile" => set.find_syntax_by_name("Makefile"),
        "cmakelists.txt" => set.find_syntax_by_name("CMake"),
        "jenkinsfile" | "vagrantfile" | "gemfile" | "rakefile" | "podfile" => {
            set.find_syntax_by_name(if lower == "jenkinsfile" { "Groovy" } else { "Ruby" })
        }
        _ => None,
    };
    special
        .or_else(|| by_ext(name))
        .or_else(|| by_ext(&lower))
        .or_else(|| lower.strip_prefix('.').and_then(by_ext))
        .or_else(|| {
            let mut parts = lower.rsplitn(3, '.');
            let (last, prev) = (parts.next()?, parts.next()?);
            parts.next()?;
            by_ext(&format!("{prev}.{last}"))
        })
        .or_else(|| by_ext(ext))
        .or_else(|| by_ext(&ext.to_lowercase()))
        .or_else(|| match ext.to_ascii_lowercase().as_str() {
            "jsonc" | "json5" | "webmanifest" => by_ext("json"),
            "mjs" | "cjs" => by_ext("js"),
            "jsx" => set.find_syntax_by_name("TypeScriptReact").or_else(|| by_ext("js")),
            "kts" => by_ext("kt"),
            "psm1" | "psd1" => by_ext("ps1"),
            "props" | "targets" | "csproj" | "vbproj" | "fsproj" | "vcxproj" | "xaml" | "svg"
            | "plist" | "resx" => by_ext("xml"),
            "conf" | "cnf" | "service" | "socket" | "timer" | "mount" | "editorconfig" => {
                by_ext("ini")
            }
            "env" => set.find_syntax_by_name("DotENV"),
            _ => None,
        })
        .or_else(|| lower.starts_with(".env").then(|| set.find_syntax_by_name("DotENV")).flatten())
        .or_else(|| text.lines().next().and_then(|l| set.find_syntax_by_first_line(l)))
        .filter(|s| s.name != "Plain Text")
}

pub fn highlight(text: &str, name: &str, ext: &str, dark: bool) -> Option<Vec<CodeSpan>> {
    let set = syntaxes();
    let syntax = syntax_for(set, name, ext, text)?;
    let theme = theme(dark);
    let plain = theme.settings.foreground;
    let mut hl = HighlightLines::new(syntax, theme);
    let mut spans = Vec::new();
    let mut offset = 0;
    for line in syntect::util::LinesWithEndings::from(text) {
        if line.len() > 4096 {
            offset += line.len();
            continue;
        }
        let Ok(ranges) = hl.highlight_line(line, set) else { return None };
        for (style, piece) in ranges {
            let start = offset;
            let end = offset + piece.len();
            offset = end;
            let fg = style.foreground;
            let bold = style.font_style.contains(FontStyle::BOLD);
            let italic = style.font_style.contains(FontStyle::ITALIC);
            if piece.trim().is_empty() || (Some(fg) == plain && !bold && !italic) {
                continue;
            }
            spans.push((start, end, [fg.r, fg.g, fg.b], bold, italic));
        }
    }
    Some(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_languages_by_whole_names() {
        let set = syntaxes();
        let name = |n: &str, e: &str| syntax_for(set, n, e, "x").map(|s| s.name.clone());
        assert_eq!(name(".htaccess", "").as_deref(), Some("Apache Conf"));
        assert_eq!(name(".gitignore", "").as_deref(), Some("Git Ignore"));
        assert_eq!(name(".env.local", "local").as_deref(), Some("DotENV"));
        assert_eq!(name(".env.my", "my").as_deref(), Some("DotENV"));
        assert_eq!(name("Cargo.lock", "lock").as_deref(), Some("TOML"));
        assert_eq!(name("nginx.conf", "conf").as_deref(), Some("nginx"));
        assert_eq!(name("index.HTML", "HTML").as_deref(), Some("HTML"));
        assert_eq!(name("app.jsx", "jsx").as_deref(), Some("TypeScriptReact"));
        assert_eq!(name("page.html.twig", "twig").as_deref(), Some("HTML (Twig)"));
        assert!(name("notes", "").is_none());
    }

    #[test]
    fn highlights_known_languages_only() {
        let rust = "fn main() {\n    let x = 42; // answer\n}\n";
        let spans = highlight(rust, "main.rs", "rs", true).unwrap();
        assert!(!spans.is_empty());
        for &(start, end, ..) in &spans {
            assert!(end <= rust.len() && rust.is_char_boundary(start) && rust.is_char_boundary(end));
        }
        assert!(highlight("a = 1\n", "Cargo.toml", "toml", false).is_some());
        assert!(highlight("FROM debian\n", "Dockerfile", "", true).is_some());
        assert!(highlight("hello", "notes.weird", "weird", true).is_none());
    }
}
