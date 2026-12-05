//! Thumbnails the freedesktop way (Linux): the shared cache in
//! `$XDG_CACHE_HOME/thumbnails` that file managers and thumbnailers fill, and,
//! on a miss, the installed `.thumbnailer` programs. Other systems get `None`.

use std::path::Path;

use super::Bgra;

/// A cached or freshly generated thumbnail of `path`, at least `side` px when
/// the cache has one that large.
#[cfg(target_os = "linux")]
pub fn thumbnail(path: &Path, side: u32) -> Option<Bgra> {
    imp::thumbnail(path, side)
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
pub fn thumbnail(_path: &Path, _side: u32) -> Option<Bgra> {
    None
}

#[cfg(target_os = "linux")]
mod imp {
    use std::io::Cursor;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::OnceLock;
    use std::time::{Duration, UNIX_EPOCH};

    use md5::{Digest as _, Md5};

    use super::super::ffmpeg::run_captured;
    use super::super::{Bgra, rgba_to_bgra};

    /// Cache folders, smallest first, with the longest side of their pictures.
    const SIZES: [(&str, u32); 4] = [("normal", 128), ("large", 256), ("x-large", 512), ("xx-large", 1024)];
    const RUN_TIMEOUT: Duration = Duration::from_secs(15);
    /// Thumbnail PNGs bigger than this are ignored.
    const MAX_PNG: u64 = 32 * 1024 * 1024;

    /// `file://` URI of an absolute path, percent-encoded the way glib does it (uppercase %02X).
    pub(super) fn file_uri(path: &Path) -> String {
        crate::util::file_uri(path)
    }

    pub(super) fn md5_hex(s: &str) -> String {
        Md5::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn cache_root() -> Option<PathBuf> {
        let base = match std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
            Some(p) => p,
            None => dirs::home_dir()?.join(".cache"),
        };
        Some(base.join("thumbnails"))
    }

    fn data_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        match std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
            Some(p) => dirs.push(p),
            None => dirs.extend(dirs::home_dir().map(|h| h.join(".local/share"))),
        }
        let sys = std::env::var("XDG_DATA_DIRS").ok().filter(|s| !s.trim().is_empty());
        let sys = sys.unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        dirs.extend(sys.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
        dirs
    }

    fn mtime_secs(path: &Path) -> Option<u64> {
        std::fs::metadata(path).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
    }

    /// Reads `Thumb::MTime` from PNG header without decoding pixel data.
    fn png_mtime(png: &[u8]) -> Option<u64> {
        let reader = png::Decoder::new(Cursor::new(png)).read_info().ok()?;
        reader
            .info()
            .uncompressed_latin1_text
            .iter()
            .find(|t| t.keyword == "Thumb::MTime")
            .and_then(|t| t.text.trim().parse().ok())
    }

    /// The `Thumb::MTime` of a thumbnail PNG, and its picture.
    #[cfg(test)]
    fn read_png(png: &[u8]) -> Option<(Option<u64>, image::RgbaImage)> {
        let mtime = png_mtime(png);
        let img = crate::viewers::util::decode_image_bytes(png).ok()?;
        Some((mtime, img.to_rgba8()))
    }

    fn read_file_limited(path: &Path) -> Option<Vec<u8>> {
        crate::util::read_limited(path, MAX_PNG).ok()
    }

    /// A valid cached thumbnail: the smallest one of at least `side` px, else
    /// the largest. Checks `Thumb::MTime` before decoding only the picked PNG.
    fn cached(root: &Path, md5: &str, mtime: u64, side: u32) -> Option<image::RgbaImage> {
        let mut valid: Vec<(u32, Vec<u8>)> = Vec::new();
        for (name, px) in SIZES {
            let Some(bytes) = read_file_limited(&root.join(name).join(format!("{md5}.png"))) else { continue };
            if png_mtime(&bytes) == Some(mtime) {
                valid.push((px, bytes));
            }
        }
        let pick = valid.iter().position(|(px, _)| *px >= side).or_else(|| valid.len().checked_sub(1))?;
        let bytes = valid.swap_remove(pick).1;
        crate::viewers::util::decode_image_bytes(&bytes).ok().map(|i| i.to_rgba8())
    }

    /// Writes `img` into the cache as the spec wants it: a temporary name in
    /// the same folder, renamed into place.
    pub(super) fn store(root: &Path, folder: &str, md5: &str, uri: &str, mtime: u64, size: u64, img: &image::RgbaImage) -> Option<PathBuf> {
        use std::os::unix::fs::DirBuilderExt as _;
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = root.join(folder);
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).ok()?;
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = dir.join(format!(".folderfox-{}-{seq}-{md5}.png", std::process::id()));
        let result = (|| -> Option<()> {
            let file = std::fs::File::create(&tmp).ok()?;
            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.width(), img.height());
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.add_text_chunk("Thumb::URI".into(), uri.into()).ok()?;
            enc.add_text_chunk("Thumb::MTime".into(), mtime.to_string()).ok()?;
            enc.add_text_chunk("Thumb::Size".into(), size.to_string()).ok()?;
            let mut w = enc.write_header().ok()?;
            w.write_image_data(img.as_raw()).ok()?;
            w.finish().ok()?;
            Some(())
        })();
        let dest = dir.join(format!("{md5}.png"));
        if result.is_some() && std::fs::rename(&tmp, &dest).is_ok() {
            Some(dest)
        } else {
            let _ = std::fs::remove_file(&tmp);
            None
        }
    }

    // ---- MIME types from shared-mime-info globs ----

    pub(super) struct Glob {
        weight: u32,
        mime: String,
        /// Lower-cased unless the glob is case-sensitive.
        pattern: String,
        case_sensitive: bool,
    }

    /// Lines of `globs2`: `weight:mime:glob[:flags]`.
    pub(super) fn parse_globs(text: &str) -> Vec<Glob> {
        text.lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                let mut it = l.splitn(4, ':');
                let weight = it.next()?.trim().parse().ok()?;
                let mime = it.next()?.trim().to_string();
                let pattern = it.next()?.to_string();
                let case_sensitive = it.next().is_some_and(|f| f.split(',').any(|x| x.trim() == "cs"));
                if mime.is_empty() || pattern.is_empty() {
                    return None;
                }
                let pattern = if case_sensitive { pattern } else { pattern.to_lowercase() };
                Some(Glob { weight, mime, pattern, case_sensitive })
            })
            .collect()
    }

    /// The MIME type for a file name: highest weight, then longest pattern.
    pub(super) fn mime_for(globs: &[Glob], name: &str) -> Option<String> {
        let lower = name.to_lowercase();
        globs
            .iter()
            .filter(|g| crate::util::glob_match(&g.pattern, if g.case_sensitive { name } else { &lower }))
            .max_by_key(|g| (g.weight, g.pattern.len()))
            .map(|g| g.mime.clone())
    }

    fn globs() -> &'static [Glob] {
        static GLOBS: OnceLock<Vec<Glob>> = OnceLock::new();
        GLOBS.get_or_init(|| {
            // User and system files all count; the first directory wins ties by coming first.
            let mut all = Vec::new();
            for d in data_dirs() {
                if let Ok(text) = std::fs::read_to_string(d.join("mime/globs2")) {
                    all.extend(parse_globs(&text));
                }
            }
            all
        })
    }

    // ---- .thumbnailer files ----

    pub(super) struct Thumbnailer {
        pub(super) exec: String,
        pub(super) mimes: Vec<String>,
    }

    pub(super) fn parse_thumbnailer(text: &str) -> Option<Thumbnailer> {
        let (mut in_entry, mut exec, mut mimes) = (false, None, Vec::new());
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                in_entry = line == "[Thumbnailer Entry]";
            } else if in_entry && let Some((k, v)) = line.split_once('=') {
                match k.trim() {
                    "Exec" => exec = Some(v.trim().to_string()),
                    "MimeType" => mimes = v.split(';').map(|m| m.trim().to_string()).filter(|m| !m.is_empty()).collect(),
                    _ => {}
                }
            }
        }
        Some(Thumbnailer { exec: exec?, mimes })
    }

    fn thumbnailers() -> &'static [Thumbnailer] {
        static LIST: OnceLock<Vec<Thumbnailer>> = OnceLock::new();
        LIST.get_or_init(|| {
            let mut out = Vec::new();
            for d in data_dirs() {
                let Ok(rd) = std::fs::read_dir(d.join("thumbnailers")) else { continue };
                let mut files: Vec<PathBuf> =
                    rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "thumbnailer")).collect();
                files.sort();
                for f in files {
                    if let Some(t) = std::fs::read_to_string(&f).ok().and_then(|s| parse_thumbnailer(&s)) {
                        out.push(t);
                    }
                }
            }
            out
        })
    }

    /// Splits a Desktop Entry `Exec` value into arguments (double quotes,
    /// single quotes and backslashes; no shell).
    pub(super) fn split_exec(exec: &str) -> Vec<String> {
        let (mut args, mut cur, mut have) = (Vec::new(), String::new(), false);
        let mut quote: Option<char> = None;
        let mut chars = exec.chars().peekable();
        while let Some(c) = chars.next() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some('"'), '\\') | (None, '\\') => {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                }
                (Some(_), c) => cur.push(c),
                (None, '"' | '\'') => {
                    quote = Some(c);
                    have = true;
                }
                (None, c) if c.is_whitespace() => {
                    if have || !cur.is_empty() {
                        args.push(std::mem::take(&mut cur));
                        have = false;
                    }
                }
                (None, c) => cur.push(c),
            }
        }
        if have || !cur.is_empty() {
            args.push(cur);
        }
        args
    }

    /// `%i` input file, `%u` its URI, `%o` output file, `%s` size, `%%`.
    pub(super) fn expand(arg: &str, input: &Path, uri: &str, output: &Path, size: u32) -> String {
        let mut out = String::new();
        let mut chars = arg.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('i') => out.push_str(&input.to_string_lossy()),
                Some('u') => out.push_str(uri),
                Some('o') => out.push_str(&output.to_string_lossy()),
                Some('s') => out.push_str(&size.to_string()),
                Some('%') => out.push('%'),
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
                None => out.push('%'),
            }
        }
        out
    }

    /// Runs `exec` for `input` into a temporary PNG and decodes it.
    pub(super) fn run_thumbnailer(exec: &str, input: &Path, uri: &str, size: u32) -> Option<image::RgbaImage> {
        use std::os::unix::fs::DirBuilderExt as _;
        let words = split_exec(exec);
        let (program, rest) = words.split_first()?;
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_dir = dirs::cache_dir()
            .map(|d| d.join("FolderFox/thumb-tmp"))
            .unwrap_or_else(|| std::env::temp_dir().join(format!("folderfox-thumb-{}", unsafe { libc::getuid() })));
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&tmp_dir);
        let output = tmp_dir.join(format!("thumb-{}-{n}.png", std::process::id()));
        let mut cmd = Command::new(program);
        cmd.args(rest.iter().map(|a| expand(a, input, uri, &output, size)));
        let ran = run_captured(&mut cmd, RUN_TIMEOUT, 1 << 20).is_some();
        let bytes = if ran { read_file_limited(&output) } else { None };
        let _ = std::fs::remove_file(&output);
        let bytes = bytes?;
        // Thumbnailers write PNG, but accept whatever the image crate knows.
        crate::viewers::util::decode_image_bytes(&bytes).ok().map(|i| i.to_rgba8())
    }

    pub(super) fn thumbnail(path: &Path, side: u32) -> Option<Bgra> {
        let path = std::fs::canonicalize(path).ok()?;
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let root = cache_root()?;
        // Never thumbnail the thumbnails.
        if path.starts_with(&root) {
            return None;
        }
        let side = side.clamp(16, super::super::MAX_SIDE);
        let mtime = mtime_secs(&path)?;
        let uri = file_uri(&path);
        let md5 = md5_hex(&uri);
        if let Some(img) = cached(&root, &md5, mtime, side) {
            return Some(rgba_to_bgra(img));
        }
        let name = path.file_name()?.to_string_lossy().into_owned();
        let mime = mime_for(globs(), &name)?;
        let tn = thumbnailers().iter().find(|t| t.mimes.contains(&mime))?;
        let (folder, size) = if side <= 256 { ("large", 256) } else { ("x-large", 512) };
        let img = run_thumbnailer(&tn.exec, &path, &uri, size)?;
        // Best effort: a read-only cache must not lose the picture.
        let _ = store(&root, folder, &md5, &uri, mtime, meta.len(), &img);
        Some(rgba_to_bgra(img))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn temp_dir(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("folderfox-xdg-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        #[test]
        fn uri_encoding_and_md5() {
            // The example from the thumbnail spec.
            let uri = file_uri(Path::new("/home/jens/photo album/me and blahblah.jpg"));
            assert_eq!(uri, "file:///home/jens/photo%20album/me%20and%20blahblah.jpg");
            // `printf %s '<uri>' | md5sum`
            assert_eq!(md5_hex(&uri), "9731ae0f3aeb34bbec332a31cd07d4cc");
            assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
            assert_eq!(file_uri(Path::new("/a/#b%c/ü.png")), "file:///a/%23b%25c/%C3%BC.png");
            assert_eq!(file_uri(Path::new("/a/b(1)+c,d;e")), "file:///a/b(1)+c,d%3Be");
        }

        #[test]
        fn globs_pick_by_weight_and_case() {
            let g = parse_globs(
                "# comment\n50:image/png:*.png\n50:application/x-tar:*.tar\n50:application/gzip:*.gz\n\
                 60:application/x-compressed-tar:*.tar.gz\n50:text/x-makefile:Makefile:cs\n50:image/jpeg:*.jp?g\n",
            );
            assert_eq!(mime_for(&g, "Photo.PNG").as_deref(), Some("image/png"));
            assert_eq!(mime_for(&g, "a.tar.gz").as_deref(), Some("application/x-compressed-tar"));
            assert_eq!(mime_for(&g, "b.gz").as_deref(), Some("application/gzip"));
            assert_eq!(mime_for(&g, "Makefile").as_deref(), Some("text/x-makefile"));
            assert_eq!(mime_for(&g, "makefile"), None);
            assert_eq!(mime_for(&g, "x.jpeg").as_deref(), Some("image/jpeg"));
            assert_eq!(mime_for(&g, "x.unknown"), None);
        }

        #[test]
        fn thumbnailer_file_and_exec_splitting() {
            let t = parse_thumbnailer(
                "[Thumbnailer Entry]\nTryExec=foo\nExec=foo --size=%s \"%i\" 'a b' -o %o %%\nMimeType=image/png;image/jpeg;\n",
            )
            .unwrap();
            assert_eq!(t.mimes, ["image/png", "image/jpeg"]);
            let words = split_exec(&t.exec);
            assert_eq!(words, ["foo", "--size=%s", "%i", "a b", "-o", "%o", "%%"]);
            let out = Path::new("/tmp/o.png");
            assert_eq!(expand("--size=%s", Path::new("/x"), "u", out, 256), "--size=256");
            assert_eq!(expand("%i|%u|%o|%%", Path::new("/x y"), "file:///x%20y", out, 1), "/x y|file:///x%20y|/tmp/o.png|%");
            assert!(parse_thumbnailer("[Other]\nExec=x\n").is_none());
        }

        #[test]
        fn png_text_roundtrip_and_cache_lookup() {
            let root = temp_dir("cache");
            let mut img = image::RgbaImage::new(4, 2);
            img.put_pixel(1, 1, image::Rgba([10, 20, 30, 255]));
            let uri = "file:///tmp/x.txt";
            let md5 = md5_hex(uri);
            let dest = store(&root, "large", &md5, uri, 1234, 99, &img).unwrap();
            assert!(!std::fs::read_dir(root.join("large")).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with('.')));
            let (m, back) = read_png(&std::fs::read(&dest).unwrap()).unwrap();
            assert_eq!(m, Some(1234));
            assert_eq!(back, img);
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(root.join("large")).unwrap().permissions().mode() & 0o777, 0o700);
            assert!(cached(&root, &md5, 1234, 256).is_some());
            assert!(cached(&root, &md5, 1235, 256).is_none(), "stale mtime");
            assert!(cached(&root, &md5, 1234, 4000).is_some(), "falls back to the largest");
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn thumbnailer_runs_without_a_shell() {
            let dir = temp_dir("run");
            let input = dir.join("in file.png");
            let mut img = image::RgbaImage::new(3, 3);
            img.put_pixel(0, 0, image::Rgba([1, 2, 3, 255]));
            img.save(&input).unwrap();
            let got = run_thumbnailer("cp \"%i\" %o", &input, "u", 256).unwrap();
            assert_eq!(got.get_pixel(0, 0).0, [1, 2, 3, 255]);
            assert!(run_thumbnailer("definitely-not-a-program %i %o", &input, "u", 256).is_none());
            assert!(run_thumbnailer("false", &input, "u", 256).is_none());
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
