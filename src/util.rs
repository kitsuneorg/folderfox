//! Shared cross-platform utilities: config paths, atomic file writes,
//! bounded reads, URI encoding, linear glob matching, executable lookup, and
//! platform-aware path comparison.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static TLS_ONCE: std::sync::Once = std::sync::Once::new();

/// Installs the ring CryptoProvider for rustls. `ureq` is built with
/// `rustls-no-provider`, so its agents use this process-wide default.
#[allow(deprecated)] // ring is required to keep aws-lc-rs out of the build
pub fn ensure_tls_provider() {
    TLS_ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// `<config>/FolderFox` (or portable folder / `FOLDERFOX_CONFIG_DIR` override).
pub fn config_dir() -> Option<PathBuf> {
    let env_dir = std::env::var_os("FOLDERFOX_CONFIG_DIR").map(PathBuf::from);
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from));
    let default_dir = dirs::config_dir().map(|d| d.join("FolderFox"));
    folderfox_core::config::resolve_config_dir(env_dir.as_deref(), exe_dir.as_deref(), default_dir)
}

/// Loads JSON with AV-lock retries and automatic `.corrupt-<ts>` backup on parse failure.
pub fn load_json_resilient<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    folderfox_core::config::load_json_resilient(path)
}

/// Writes `bytes` to a unique sibling temp file and atomically renames it into
/// `path`. When `private` is true, Unix files are created with mode `0o600`.
///
/// Refuses (with an error) to replace a config that failed to load because of a
/// read error: the in-memory state came from defaults, so saving would destroy
/// the user's file. The temp file is fsynced before the rename and, on Unix,
/// the parent directory is fsynced best-effort afterwards.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8], private: bool) -> std::io::Result<()> {
    if folderfox_core::config::is_unreadable(path) {
        crate::debug_log!("refusing to overwrite unreadable config {}", path.display());
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "config file could not be read earlier; not overwriting it",
        ));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stem = path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let tmp = path.with_file_name(format!(".{stem}.{pid}.{seq}.tmp"));

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        #[cfg(not(unix))]
        let _ = private;
        f.write_all(bytes)?;
        f.flush()?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    for attempt in 0..4u32 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => {
                #[cfg(unix)]
                if let Some(dir) = path.parent()
                    && let Ok(d) = std::fs::File::open(dir)
                {
                    let _ = d.sync_all();
                }
                return Ok(());
            }
            Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 3 => {
                std::thread::sleep(std::time::Duration::from_millis(8 * (attempt as u64 + 1)));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Serializes `val` as pretty JSON and writes it atomically.
pub fn write_json_atomic<T: serde::Serialize>(path: &Path, val: &T, private: bool) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(val).map_err(std::io::Error::other)?;
    write_bytes_atomic(path, &bytes, private)
}

/// Reads at most `max_bytes` from a regular file.
pub fn read_limited(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    if meta.len() > max_bytes {
        return Err(format!("file exceeds {} MB limit", (max_bytes >> 20).max(1)));
    }
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(1 << 20));
    f.take(max_bytes + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("file exceeds {} MB limit", (max_bytes >> 20).max(1)));
    }
    Ok(buf)
}

/// Linear-time glob matcher supporting `*` and `?` over Unicode scalar values.
pub fn glob_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut back) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            back = ti;
        } else if let Some(s) = star {
            pi = s + 1;
            back += 1;
            ti = back;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// RFC 3986 `file://` URI with uppercase `%02X` percent-encoding (matches GLib/freedesktop).
pub fn file_uri(path: &Path) -> String {
    #[cfg(unix)]
    let raw: Vec<u8> = {
        use std::os::unix::ffi::OsStrExt as _;
        path.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let raw: Vec<u8> = {
        let s = path.to_string_lossy().replace('\\', "/");
        if s.as_bytes().get(1) == Some(&b':') {
            format!("/{s}").into_bytes()
        } else {
            s.into_bytes()
        }
    };
    let mut out = String::with_capacity(7 + raw.len() * 2);
    out.push_str("file://");
    for &b in &raw {
        // glib's g_filename_to_uri set: thumbnail cache names are MD5s of it.
        if b.is_ascii_alphanumeric() || b"-_.!~*'()/&=:@+$,".contains(&b) {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Searches `PATH` for an executable file named `name`, then the programs
/// downloaded from the settings.
pub fn find_executable(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        // A relative folder would mean the current one.
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        if candidate.extension().is_none() {
            let exe = dir.join(format!("{name}.exe"));
            if is_executable(&exe) {
                return Some(exe);
            }
        }
    }
    crate::deps::path(&format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

pub fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Platform-aware path comparison (case-insensitive on Windows).
pub fn path_eq(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        path_key(a) == path_key(b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// Platform-aware `path.starts_with(base)` (case-insensitive on Windows).
pub fn path_starts_with(path: &Path, base: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut pc = path.components();
        for bc in base.components() {
            let Some(c) = pc.next() else { return false };
            if c.as_os_str().to_string_lossy().to_lowercase() != bc.as_os_str().to_string_lossy().to_lowercase() {
                return false;
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        path.starts_with(base)
    }
}

/// Canonical lookup key for a path or filename (lowercased on Windows).
pub fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    #[cfg(windows)]
    {
        s.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}

/// Case-folds a file/folder name for key lookup (lowercased on Windows, exact on Unix).
pub fn name_key(name: &str) -> String {
    #[cfg(windows)]
    {
        name.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        name.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_linear_and_unicode() {
        assert!(glob_match("*.jpg", "photo.jpg"));
        assert!(!glob_match("*.jpg", "photo.png"));
        assert!(glob_match("файл-?.txt", "файл-1.txt"));
        assert!(!glob_match("файл-?.txt", "файл-12.txt"));
        // Pathological backtracking case for naive recursive matchers must return quickly.
        let pat = "*a*a*a*a*a*a*a*a*b";
        let text = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert!(!glob_match(pat, text));
    }

    #[test]
    fn file_uri_uppercase_percent() {
        let p = Path::new("/tmp/тест 1.png");
        let u = file_uri(p);
        assert!(u.starts_with("file:///"));
        assert!(u.contains("%D1%82%D0%B5%D1%81%D1%82%201.png"), "uri was {u}");
    }

    #[test]
    fn atomic_write_and_limited_read() {
        let dir = std::env::temp_dir().join(format!("folderfox-util-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("cfg.json");
        write_bytes_atomic(&file, b"{\"ok\":true}", true).unwrap();
        assert_eq!(read_limited(&file, 1024).unwrap(), b"{\"ok\":true}");
        assert!(read_limited(&file, 4).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_refuses_unreadable_config() {
        let dir = std::env::temp_dir().join(format!("folderfox-util-unread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cfg.json");
        std::fs::write(&file, [0xff, 0xfe, 0x80]).unwrap();
        let _: std::collections::HashMap<String, String> = load_json_resilient(&file);
        assert!(write_json_atomic(&file, &1u32, false).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), [0xff, 0xfe, 0x80]);
        folderfox_core::config::clear_unreadable(&file);
        write_json_atomic(&file, &1u32, false).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), "1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_prefix_and_eq() {
        #[cfg(windows)]
        {
            assert!(path_eq(Path::new(r"C:\Foo\Bar"), Path::new(r"c:\foo\bar")));
            assert!(path_starts_with(Path::new(r"c:\Users\Alice\Docs"), Path::new(r"C:\users\alice")));
            assert!(!path_starts_with(Path::new(r"C:\Users\Alice2"), Path::new(r"C:\Users\Alice")));
        }
        #[cfg(not(windows))]
        {
            assert!(!path_eq(Path::new("/tmp/Foo"), Path::new("/tmp/foo")));
            assert!(path_starts_with(Path::new("/tmp/a/b"), Path::new("/tmp/a")));
        }
    }
}
