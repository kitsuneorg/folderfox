//! Dev builds only: a sandbox folder of fake files for checking the UI
//! (every previewable type, awkward names, huge folders, links, broken files).

#![cfg(feature = "dev")]

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const MARKER: &str = ".folderfox-testdata";

static START: OnceLock<PathBuf> = OnceLock::new();

/// The sandbox opened by `--test-data`, if it was given.
pub fn start_dir() -> Option<PathBuf> {
    START.get().cloned()
}

pub fn default_root() -> PathBuf {
    std::env::temp_dir().join("folderfox-testdata")
}

/// Handles `--test-data [DIR]`: generates the sandbox and makes it the start folder.
pub fn handle_cli() {
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        if a != "--test-data" {
            continue;
        }
        let root = args
            .next()
            .filter(|n| !n.to_string_lossy().starts_with("--"))
            .map(PathBuf::from)
            .unwrap_or_else(default_root);
        match generate(&root) {
            Ok(dir) => {
                eprintln!("folderfox: test data in {}", dir.display());
                let _ = START.set(dir);
            }
            Err(e) => {
                eprintln!("folderfox: test data failed: {e}");
                std::process::exit(2);
            }
        }
        return;
    }
}

/// Empties `root` (only when it holds our marker file) and fills it with test data.
pub fn generate(root: &Path) -> io::Result<PathBuf> {
    prepare(root)?;
    let root = root.to_path_buf();
    fs::write(root.join(MARKER), "Created by folderfox --test-data; safe to delete.\n")?;
    let mut warn = Vec::new();
    // Required parts fail the run; the platform-dependent ones only warn.
    images(&root.join("images"))?;
    texts(&root.join("text"))?;
    code(&root.join("code"))?;
    archives(&root.join("archives"))?;
    broken(&root.join("broken"))?;
    names(&root, &mut warn)?;
    big(&root, &mut warn)?;
    for (what, r) in [
        ("deep", deep(&root.join("deep"))),
        ("git", git(&root.join("repo"))),
        ("links", links(&root.join("links"))),
        ("sparse", sparse(&root.join("sparse"))),
    ] {
        if let Err(e) = r {
            warn.push(format!("{what}: {e}"));
        }
    }
    for w in warn {
        eprintln!("folderfox: test data warning: {w}");
    }
    Ok(root)
}

/// Creates `root`, or empties it after checking that it is ours.
fn prepare(root: &Path) -> io::Result<()> {
    if root.parent().is_none() || Some(root.to_path_buf()) == dirs::home_dir() {
        return Err(io::Error::other("refusing to use this folder"));
    }
    match fs::symlink_metadata(root) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
            return Err(io::Error::other("target is not a plain folder"));
        }
        Ok(_) => {
            if root.join(MARKER).is_file() {
                make_writable(root);
                fs::remove_dir_all(root)?;
            } else if fs::read_dir(root)?.next().is_some() {
                return Err(io::Error::other("folder is not empty and has no test-data marker"));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::create_dir_all(root)
}

/// Clears read-only flags (Windows cannot delete such files).
fn make_writable(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(t) = e.file_type() else { continue };
        if t.is_symlink() {
            continue;
        }
        if t.is_dir() {
            make_writable(&e.path());
        } else if let Ok(m) = e.metadata() {
            let mut p = m.permissions();
            if p.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                p.set_readonly(false);
                let _ = fs::set_permissions(e.path(), p);
            }
        }
    }
}

fn w(dir: &Path, name: &str, data: impl AsRef<[u8]>) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join(name), data)
}

/// Deterministic pseudo-random bytes.
fn noise(n: usize, mut x: u64) -> Vec<u8> {
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

fn gradient(wd: u32, ht: u32) -> image::RgbaImage {
    image::RgbaImage::from_fn(wd, ht, |x, y| {
        let c = ((x / 16 + y / 16) % 2) as u8 * 40;
        image::Rgba([(x * 255 / wd) as u8 / 2 + c, (y * 255 / ht) as u8, 160, 255])
    })
}

fn images(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let img = gradient(320, 200);
    let map = |e: image::ImageError| io::Error::other(e.to_string());
    img.save(dir.join("picture.png")).map_err(map)?;
    img.save(dir.join("picture.gif")).map_err(map)?;
    img.save(dir.join("picture.webp")).map_err(map)?;
    img.save(dir.join("picture.bmp")).map_err(map)?;
    image::DynamicImage::ImageRgba8(img.clone()).to_rgb8().save(dir.join("photo.jpg")).map_err(map)?;
    gradient(4000, 3000).save(dir.join("large.png")).map_err(map)?;
    gradient(1, 1).save(dir.join("pixel.png")).map_err(map)?;
    w(
        dir,
        "vector.svg",
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="160" viewBox="0 0 240 160">
<rect width="240" height="160" fill="#223"/><circle cx="80" cy="80" r="50" fill="#e94"/>
<path d="M140 120 L180 40 L220 120 Z" fill="#4ae"/><text x="12" y="150" fill="#fff" font-size="14">FolderFox</text></svg>
"##,
    )
}

fn texts(dir: &Path) -> io::Result<()> {
    w(dir, "note.txt", "Plain text.\nSecond line.\nТретья строка, кириллица.\n")?;
    w(dir, "readme.md", "# Title\n\nSome *emphasis*, a [link](https://example.com) and `code`.\n\n- one\n- two\n\n```rust\nfn main() {}\n```\n")?;
    w(dir, "data.json", "{\n  \"name\": \"folderfox\",\n  \"list\": [1, 2, 3],\n  \"nested\": {\"ok\": true, \"v\": null}\n}\n")?;
    w(dir, "config.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[deps]\nx = { version = \"1\" }\n")?;
    w(dir, "config.yaml", "name: demo\nitems:\n  - a\n  - b\nnested:\n  key: value\n")?;
    w(dir, "table.csv", "id,name,qty\n1,apple,10\n2,pear,5\n3,\"plum, red\",7\n")?;
    w(dir, "empty.txt", "")?;
    w(dir, "crlf.txt", "line one\r\nline two\r\n")?;
    w(dir, "utf16.txt", [0xFF, 0xFE, b'h', 0, b'i', 0, b'\n', 0])
}

fn code(dir: &Path) -> io::Result<()> {
    let files: [(&str, &str); 18] = [
        ("main.rs", "fn main() {\n    println!(\"hello {}\", 42);\n}\n"),
        ("app.py", "def f(x: int) -> int:\n    return x * 2\n\nprint(f(21))\n"),
        ("index.js", "const f = (x) => x * 2;\nconsole.log(f(21));\n"),
        ("mod.ts", "export function f(x: number): number { return x * 2; }\n"),
        ("main.go", "package main\n\nfunc main() { println(\"hi\") }\n"),
        ("Main.java", "public class Main { public static void main(String[] a) { System.out.println(1); } }\n"),
        ("main.c", "#include <stdio.h>\nint main(void) { puts(\"hi\"); return 0; }\n"),
        ("main.cpp", "#include <iostream>\nint main() { std::cout << \"hi\\n\"; }\n"),
        ("Program.cs", "class P { static void Main() { System.Console.WriteLine(1); } }\n"),
        ("run.sh", "#!/bin/sh\nset -e\necho \"hi $1\"\n"),
        ("page.html", "<!doctype html>\n<html><body><h1 class=\"t\">Hi</h1></body></html>\n"),
        ("style.css", "body { margin: 0; color: #333; }\n.t { font-weight: bold; }\n"),
        ("query.sql", "SELECT id, name FROM users WHERE id > 10 ORDER BY name;\n"),
        ("script.rb", "puts [1, 2, 3].map { |x| x * 2 }.inspect\n"),
        ("main.lua", "local t = {1, 2, 3}\nprint(#t)\n"),
        (".htaccess", "RewriteEngine On\nRewriteRule ^old$ /new [R=301,L]\n"),
        ("Dockerfile", "FROM debian:stable-slim\nRUN apt-get update\nCMD [\"sh\"]\n"),
        ("Makefile", "all:\n\techo build\n\n.PHONY: all\n"),
    ];
    for (name, body) in files {
        w(dir, name, body)?;
    }
    Ok(())
}

fn archives(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    folderfox_archive::zip_arc::write_memory_entries(
        &dir.join("sample.zip"),
        &[
            ("readme.txt", b"inside a zip\n"),
            ("folder/", b""),
            ("folder/inner.txt", b"nested file\n"),
            ("папка/файл.txt", "кириллица\n".as_bytes()),
        ],
    )?;
    folderfox_archive::tar_arc::write_tar_gz_memory(
        &dir.join("sample.tar.gz"),
        &[("a.txt", b"alpha\n"), ("sub/b.txt", b"beta\n")],
    )?;
    Ok(())
}

/// Clearly broken files, to check that previews fail gracefully.
fn broken(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut png = Vec::new();
    let enc = image::codecs::png::PngEncoder::new(&mut png);
    image::ImageEncoder::write_image(enc, gradient(64, 64).as_raw(), 64, 64, image::ExtendedColorType::Rgba8)
        .map_err(|e| io::Error::other(e.to_string()))?;
    png.truncate(png.len() / 2);
    w(dir, "truncated.png", png)?;
    w(dir, "invalid.zip", [b"PK\x03\x04".as_slice(), &noise(300, 7)].concat())?;
    w(dir, "random.jpg", noise(4096, 99))?;
    w(dir, "fake.pdf", b"%PDF-1.4\nnot really a pdf\n")?;
    w(dir, "binary.txt", noise(2048, 5))
}

fn names(root: &Path, warn: &mut Vec<String>) -> io::Result<()> {
    let dir = root.join("names");
    fs::create_dir_all(&dir)?;
    #[allow(unused_mut)]
    let mut list: Vec<String> = vec![
        "Привет, мир.txt".into(),
        "файл с пробелами  и  двойными.txt".into(),
        "emoji 😀🚀 file.txt".into(),
        "日本語のファイル.txt".into(),
        format!("{}.txt", "x".repeat(236)),
        " leading space.txt".into(),
        "(parens) [brackets] {braces} & #hash %percent.txt".into(),
        ".dotfile".into(),
    ];
    #[cfg(not(windows))]
    list.extend(["trailing dot.", "trailing space ", "Case.txt", "case.txt", "CASE.TXT"].map(String::from));
    for n in list {
        if let Err(e) = fs::write(dir.join(&n), format!("{n}\n")) {
            warn.push(format!("name {:?}: {e}", n.chars().take(20).collect::<String>()));
        }
    }
    // Hidden files and folders.
    w(&dir, ".hidden.txt", "hidden\n")?;
    w(&dir.join(".hidden-dir"), "inside.txt", "in hidden folder\n")
}

fn big(root: &Path, warn: &mut Vec<String>) -> io::Result<()> {
    // Folder with 10 000 small files.
    let many = root.join("many");
    fs::create_dir_all(&many)?;
    for i in 0..10_000u32 {
        if let Err(e) = fs::write(many.join(format!("file-{i:05}.txt")), format!("{i}\n")) {
            warn.push(format!("many: {e}"));
            break;
        }
    }
    // 30 MB text log for the streaming viewer.
    fs::create_dir_all(root.join("log"))?;
    let mut f = BufWriter::new(File::create(root.join("log").join("huge.log"))?);
    let mut written = 0usize;
    let mut i = 0u64;
    while written < 30 << 20 {
        let line = format!("2026-01-01T00:00:{:02}Z INFO [worker-{}] request {} handled in {} ms\n", i % 60, i % 8, i, i % 997);
        f.write_all(line.as_bytes())?;
        written += line.len();
        i += 1;
    }
    f.flush()
}

fn deep(dir: &Path) -> io::Result<()> {
    let mut p = dir.to_path_buf();
    for i in 1..=30 {
        p.push(format!("level-{i:02}"));
    }
    fs::create_dir_all(&p)?;
    fs::write(p.join("bottom.txt"), "30 levels down\n")
}

/// A sparse 5 GB file (no disk space used on most Unix filesystems).
fn sparse(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::create_dir_all(dir)?;
        File::create(dir.join("sparse-5GB.bin"))?.set_len(5 << 30)?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn git(dir: &Path) -> io::Result<()> {
    w(dir, ".gitignore", "*.log\nbuild/\nsecret.txt\n")?;
    w(dir, "tracked.txt", "tracked\n")?;
    w(dir, "debug.log", "ignored\n")?;
    w(dir, "secret.txt", "ignored\n")?;
    w(&dir.join("build"), "out.bin", "ignored\n")?;
    // Optional: skipped when git is not installed.
    let _ = crate::gitcmd::git(dir).args(["init", "-q"]).status();
    Ok(())
}

fn links(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    w(dir, "target.txt", "link target\n")?;
    w(&dir.join("target-dir"), "inside.txt", "inside\n")?;
    let ro = dir.join("read-only.txt");
    fs::write(&ro, "read only\n")?;
    let mut p = fs::metadata(&ro)?.permissions();
    p.set_readonly(true);
    fs::set_permissions(&ro, p)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("target.txt", dir.join("link-to-file"))?;
        symlink("target-dir", dir.join("link-to-dir"))?;
        symlink("missing-target", dir.join("link-broken"))?;
        symlink("loop-b", dir.join("loop-a"))?;
        symlink("loop-a", dir.join("loop-b"))?;
        symlink(".", dir.join("link-to-self"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_and_regenerates_only_own_folder() {
        let root = std::env::temp_dir().join(format!("folderfox-devdata-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        // A foreign non-empty folder is refused.
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("keep.txt"), "x").unwrap();
        assert!(generate(&root).is_err());
        assert!(root.join("keep.txt").exists());
        fs::remove_dir_all(&root).unwrap();
        generate(&root).unwrap();
        assert!(root.join("text/note.txt").is_file());
        assert!(root.join("many/file-09999.txt").is_file());
        generate(&root).unwrap();
        make_writable(&root);
        fs::remove_dir_all(&root).unwrap();
    }
}
