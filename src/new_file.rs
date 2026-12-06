//! "Create → file" in the folder context menu: a few common file types and
//! the user's templates folder (`~/Templates` on Linux, as Thunar and
//! Nautilus use it; the shell's Templates folder on Windows).

use std::io::Write as _;
use std::path::{Path, PathBuf};

/// What to create.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One of `BUILTIN` by index.
    Builtin(usize),
    /// A copy of a file from the templates folder.
    Template(PathBuf),
}

/// Built-in types: menu label, default name, contents.
pub const BUILTIN: &[(&str, &str, &str)] = &[
    ("Текстовый документ", "Новый текстовый документ.txt", ""),
    ("Markdown", "Новый документ.md", ""),
    ("JSON", "Новый файл.json", "{}\n"),
    ("HTML-страница", "Новая страница.html", HTML),
    ("Python-скрипт", "Новый скрипт.py", ""),
    #[cfg(windows)]
    ("Скрипт PowerShell", "Новый скрипт.ps1", ""),
    #[cfg(windows)]
    ("Командный файл", "Новый скрипт.bat", "@echo off\r\n"),
    #[cfg(not(windows))]
    ("Shell-скрипт", "Новый скрипт.sh", "#!/bin/sh\n"),
    ("Пустой файл", "Новый файл", ""),
];

const HTML: &str = "<!doctype html>\n<html>\n<head>\n  <meta charset=\"utf-8\">\n  <title></title>\n</head>\n<body>\n\n</body>\n</html>\n";

/// Templates bigger than this are copied but not kept for redo.
const MAX_UNDO_BYTES: u64 = 1 << 20;

/// Files of the templates folder (not hidden, sorted by name).
pub fn templates() -> Vec<PathBuf> {
    let Some(dir) = dirs::template_dir() else { return Vec::new() };
    let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| !n.starts_with('.') && n != "desktop.ini"))
        .collect();
    out.sort_by_key(|p| crate::util::name_key(&crate::fs::display_name(p)));
    out.truncate(40);
    out
}

/// Menu label of a template: its name without the extension.
pub fn template_label(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| crate::fs::display_name(p))
}

/// Name proposed in the dialog.
pub fn default_name(kind: &Kind) -> String {
    match kind {
        Kind::Builtin(i) => crate::i18n::tr(BUILTIN.get(*i).map_or("Новый файл", |k| k.1)).to_string(),
        Kind::Template(p) => crate::fs::display_name(p),
    }
}

/// Creates `dir/name` of the given kind; never replaces an existing file.
/// Returns the contents written (for redo) when they are small.
pub fn create(dir: &Path, name: &str, kind: &Kind) -> std::io::Result<Option<Vec<u8>>> {
    let path = dir.join(name);
    let bytes = match kind {
        Kind::Builtin(i) => BUILTIN.get(*i).map_or(Vec::new(), |k| k.2.as_bytes().to_vec()),
        Kind::Template(t) => {
            if std::fs::metadata(t)?.len() > MAX_UNDO_BYTES {
                copy_new(t, &path)?;
                return Ok(None);
            }
            std::fs::read(t)?
        }
    };
    write_new(&path, &bytes)?;
    Ok(Some(bytes))
}

/// Writes a file that must not exist yet (also used by redo).
pub fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    if let Err(e) = f.write_all(bytes) {
        drop(f);
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    make_executable_if_script(path, bytes);
    Ok(())
}

fn copy_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut src = std::fs::File::open(from)?;
    let mut dst = std::fs::OpenOptions::new().write(true).create_new(true).open(to)?;
    if let Err(e) = std::io::copy(&mut src, &mut dst) {
        drop(dst);
        let _ = std::fs::remove_file(to);
        return Err(e);
    }
    Ok(())
}

/// A new script with a `#!` line is made executable (Linux), as editors do.
fn make_executable_if_script(path: &Path, bytes: &[u8]) {
    #[cfg(unix)]
    if bytes.starts_with(b"#!") {
        use std::os::unix::fs::PermissionsExt as _;
        if let Ok(m) = std::fs::metadata(path) {
            let mut p = m.permissions();
            p.set_mode(p.mode() | ((p.mode() & 0o444) >> 2));
            let _ = std::fs::set_permissions(path, p);
        }
    }
    #[cfg(not(unix))]
    let _ = (path, bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn creates_without_replacing() {
        let dir = tmp("newfile");
        let json = BUILTIN.iter().position(|k| k.1.ends_with(".json")).unwrap();
        let got = create(&dir, "a.json", &Kind::Builtin(json)).unwrap();
        assert_eq!(got.as_deref(), Some(b"{}\n".as_slice()));
        assert_eq!(std::fs::read(dir.join("a.json")).unwrap(), b"{}\n");
        // An existing file is never replaced.
        std::fs::write(dir.join("b.txt"), b"keep").unwrap();
        assert!(create(&dir, "b.txt", &Kind::Builtin(0)).is_err());
        assert_eq!(std::fs::read(dir.join("b.txt")).unwrap(), b"keep");
        // A template is copied.
        std::fs::write(dir.join("tpl.odt"), b"tpl").unwrap();
        create(&dir, "c.odt", &Kind::Template(dir.join("tpl.odt"))).unwrap();
        assert_eq!(std::fs::read(dir.join("c.odt")).unwrap(), b"tpl");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn shell_script_is_executable() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tmp("newsh");
        let sh = BUILTIN.iter().position(|k| k.1.ends_with(".sh")).unwrap();
        create(&dir, "x.sh", &Kind::Builtin(sh)).unwrap();
        assert!(std::fs::metadata(dir.join("x.sh")).unwrap().permissions().mode() & 0o100 != 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
